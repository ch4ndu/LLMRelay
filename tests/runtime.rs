use agentpane::{
    auth,
    config::InstancePaths,
    control::{self, ControlRequest},
    domain::{
        AttentionActionKind, AttentionTarget, HookEnvelope, HumanCommand, LaunchConfig, Provider,
        RoleKind, RoleOverride, SessionOwner, ValidationLaunchRequest,
    },
    operations::Application,
    providers::{self, PreparedLaunch},
    store::{json_hash, Store},
    supervisor::Supervisor,
    task_cli::{self, RoleOperation, RoleRequest},
    workflow,
    workspace::{self, RepositoryInfo},
};
use base64::Engine;

#[path = "support/provider_cli.rs"]
mod provider_cli;

fn synthetic_claude_contract() -> agentpane::provider_compatibility::BundleSet {
    let codex = include_str!("../resources/provider-compatibility/codex.json");
    let mut claude: serde_json::Value = serde_json::from_str(include_str!(
        "../resources/provider-compatibility/claude.json"
    ))
    .unwrap();
    let codex_pack: serde_json::Value = serde_json::from_str(codex).unwrap();
    let mut selector = codex_pack["selectors"][0].clone();
    selector["predicate_id"] = "synthetic-claude-v1".into();
    selector["exact_version"] = "synthetic-claude-v1".into();
    for contract in selector["contracts"].as_array_mut().unwrap() {
        contract["contract_id"] =
            format!("synthetic-claude-{}", contract["role"].as_str().unwrap()).into();
        contract["native_policy_revision"] =
            providers::claude::NATIVE_SANDBOX_POLICY_REVISION.into();
        contract["launch_revision"] = providers::claude::LAUNCH_CONTRACT_REVISION.into();
        contract["resume_revision"] = providers::claude::RESUME_CONTRACT_REVISION.into();
        contract["hook_revision"] = providers::CLAUDE_HOOK_REVISION.into();
    }
    claude["selectors"] = serde_json::json!([selector]);
    agentpane::provider_compatibility::BundleSet::synthetic_for_tests(codex, &claude.to_string())
}

fn install_synthetic_codex_home(root: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;

    let home = root.join("synthetic-home");
    let codex_home = home.join(".codex");
    std::fs::create_dir_all(&codex_home).unwrap();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(
        codex_home.join("config.toml"),
        "cli_auth_credentials_store = \"file\"\n[mcp_servers]\nplain = { command = \"/synthetic/plain\" }\n\"quoted.dot\" = { command = \"/synthetic/dotted\" }\n\"rocket🚀\" = { command = \"/synthetic/unicode\" }\n",
    )
    .unwrap();
    let encode = |value: serde_json::Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.to_string())
    };
    let id_token = format!(
        "{}.{}.synthetic",
        encode(serde_json::json!({"alg":"none"})),
        encode(serde_json::json!({
            "https://api.openai.com/auth":{"chatgpt_plan_type":"pro"}
        }))
    );
    let access_token = format!(
        "{}.{}.synthetic",
        encode(serde_json::json!({"alg":"none"})),
        encode(serde_json::json!({"exp":4102444800_i64}))
    );
    std::fs::write(
        codex_home.join("auth.json"),
        serde_json::to_vec(&serde_json::json!({
            "auth_mode":"chatgpt",
            "OPENAI_API_KEY":null,
            "tokens":{
                "id_token":id_token,
                "access_token":access_token,
                "refresh_token":"synthetic-refresh-token",
                "account_id":"synthetic-account"
            },
            "last_refresh":"2099-01-01T00:00:00Z"
        }))
        .unwrap(),
    )
    .unwrap();
    std::env::remove_var("CODEX_HOME");
    std::env::set_var("HOME", home);
}

fn environment(name: &str) -> String {
    std::env::var(name).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_service_stop_cli_receives_success_before_host_exit() {
    use std::io::{BufRead, Read};
    struct ChildGuard(std::process::Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    async fn wait_for_exit(child: &mut ChildGuard) -> std::process::ExitStatus {
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            loop {
                if let Some(status) = child.0.try_wait().unwrap() {
                    return status;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("fixture process did not exit")
    }
    for (drain, signal, desktop_quit) in [
        (false, None, false),
        (true, None, false),
        (true, Some(libc::SIGINT), false),
        (true, Some(libc::SIGTERM), false),
        (true, None, true),
    ] {
        let root =
            std::env::temp_dir().join(format!("agentpane-stop-reply-{}", uuid::Uuid::new_v4()));
        let mut service = ChildGuard(
            std::process::Command::new(env!("CARGO_BIN_EXE_agentpane"))
                .args(["serve", "--data-dir"])
                .arg(&root)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        let stdout = service.0.stdout.take().unwrap();
        let startup = tokio::task::spawn_blocking(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                if line.unwrap().contains("AgentPane ready.") {
                    return;
                }
            }
            panic!("service exited before startup");
        });
        tokio::time::timeout(std::time::Duration::from_secs(15), startup)
            .await
            .unwrap()
            .unwrap();
        let paths = InstancePaths::resolve(Some(root.clone())).unwrap();
        if let Some(signal) = signal {
            let connection = rusqlite::Connection::open(&paths.database).unwrap();
            connection.execute_batch("INSERT INTO recovery_records(id,state,detail_json,created_at,updated_at)
                VALUES('database-restore-hold','attention_required','{}','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');").unwrap();
            let held = control::request(&paths.control_socket, &ControlRequest::SchedulerRunOnce)
                .await
                .unwrap_err();
            assert_eq!(
                held.to_string(),
                "coordinator execution is disabled by the database restore hold"
            );
            assert_eq!(unsafe { libc::kill(service.0.id() as i32, signal) }, 0);
            assert!(
                wait_for_exit(&mut service).await.success(),
                "one signal must finish shutdown despite the held/failed normal tick"
            );
            assert_eq!(connection.query_row("SELECT COUNT(*) FROM audit_events WHERE event_code='restart.desired_running.captured'", [], |row| row.get::<_, i64>(0)).unwrap(), 1);
            drop(agentpane::database::InstanceLock::acquire(&paths).unwrap());
            drop((connection, service));
            let _ = std::fs::remove_dir_all(root);
            let _ = std::fs::remove_dir_all(paths.socket_dir);
            continue;
        }
        let idle = control::ControlConnection::connect(&paths.control_socket)
            .await
            .unwrap();
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_agentpane"));
        if desktop_quit {
            command
                .args(["service", "--data-dir"])
                .arg(&root)
                .arg("--expected-instance-key")
                .arg(paths.root_key())
                .arg("quit");
        } else {
            command.args(["stop", "--data-dir"]).arg(&root);
            if drain {
                command.arg("--drain");
            }
        }
        command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut stop = ChildGuard(command.spawn().unwrap());
        let status = wait_for_exit(&mut stop).await;
        let mut errors = String::new();
        stop.0
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut errors)
            .unwrap();
        assert!(status.success(), "stop failed: {errors}");
        let mut output = Vec::new();
        stop.0
            .stdout
            .take()
            .unwrap()
            .read_to_end(&mut output)
            .unwrap();
        let reply: serde_json::Value = serde_json::from_slice(&output).unwrap();
        if desktop_quit {
            assert_eq!(reply["stopped"], true);
            assert_eq!(reply["instance_key"], paths.root_key());
            drop(agentpane::database::InstanceLock::acquire(&paths).unwrap());
        } else if drain {
            assert_eq!(reply["draining"], true);
            assert_eq!(reply["active"], serde_json::json!([]));
            assert_eq!(reply["active_checks"], serde_json::json!([]));
            assert_eq!(reply["unknown"], serde_json::json!([]));
            assert_eq!(reply["process_inventory"]["state"], "observed");
        } else {
            assert_eq!(reply["shutdown_requested"], true);
        }
        assert!(wait_for_exit(&mut service).await.success());
        let record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&paths.instance_file).unwrap()).unwrap();
        assert_eq!(record["status"], "stopped");
        drop((idle, stop, service));
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(paths.socket_dir);
    }
}

fn hook_cli(provider: &str, event: &str, input: &str) -> std::process::Output {
    use std::io::Write;
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_agentpane"))
        .args(["hook", "--provider", provider, "--event", event])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

async fn role(operation: RoleOperation) -> anyhow::Result<serde_json::Value> {
    let socket = std::path::PathBuf::from(environment("AGENTPANE_ROLE_SOCKET"));
    let response = task_cli::request(
        &socket,
        &RoleRequest {
            credential: environment("AGENTPANE_ROLE_TOKEN"),
            operation,
        },
    )
    .await?;
    Ok(response.result)
}

async fn managed_grandchild() {
    let root_pgid: i32 = environment("AJ_T10_ROOT_PGID").parse().unwrap();
    assert_ne!(unsafe { libc::getpgrp() }, root_pgid);
    let session = environment("AGENTPANE_SESSION_ID");
    assert_eq!(
        role(RoleOperation::ContextRole).await.unwrap(),
        "plan_reviewer"
    );
    assert!(!role(RoleOperation::Hook { envelope: HookEnvelope {
        provider: Provider::Codex,
        payload: serde_json::json!({"hook_event_name":"SessionStart","session_id":session,"cwd":environment("AJ_T10_CWD")}),
    }}).await.unwrap()["native_identity_authoritative"].as_bool().unwrap());
    assert!(role(RoleOperation::McpToolsListed).await.is_err());
    // Drive the same stdio handshake and typed report that a native MCP client uses.
    // The helper runs as a separate descendant of the attached provider process.
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut helper = Command::new(env!("CARGO_BIN_EXE_agentpane"))
        .args(["role", "mcp", "--for-role", "plan_reviewer"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = helper.stdin.take().unwrap();
    use std::io::{BufRead, BufReader};
    let mut output = BufReader::new(helper.stdout.take().unwrap());
    let mut exchange = |mut frame: serde_json::Value| {
        frame["jsonrpc"] = "2.0".into();
        writeln!(input, "{frame}").unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        serde_json::from_str::<serde_json::Value>(&line).unwrap()
    };
    let initialized = exchange(serde_json::json!({"id":1,"method":"initialize","params":{
        "protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}
    }}));
    let list = exchange(serde_json::json!({"id":2,"method":"tools/list"}));
    let report_request = serde_json::json!({"id":3,"method":"tools/call","params":{"name":"report","arguments":{"report":{
        "operation_id":"t10-report","outcome":"capability_observed",
        "summary":"L01 managed-child boundary observed",
        "evidence":["managed grandchild retained scoped evidence only"],
        "metadata":{"claimed_task_id":"another-task","validation_observation":{
            "cell":"L01","observed":"managed descendant reported through its bound role socket"
        }}
    }}}});
    let before_return = exchange(report_request.clone());
    assert_eq!(before_return["result"]["isError"], true);
    assert!(before_return["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("return keyboard control"));
    let marker = std::path::PathBuf::from(environment("AJ_T10_DESCENDANT_READY"));
    std::fs::write(marker.with_extension("listed"), b"listed").unwrap();
    t10_wait_for_marker(&marker.with_extension("returned")).await;
    let accepted = exchange(report_request);
    drop(input);
    assert!(helper.wait().unwrap().success());
    let replies = [initialized, list, accepted];
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
    let tools = replies[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["context_index", "context_page", "report"]
    );
    let report = &tools[2]["inputSchema"]["properties"]["report"];
    assert_eq!(
        report["required"],
        serde_json::json!(["operation_id", "outcome", "summary"])
    );
    let receipt: serde_json::Value =
        serde_json::from_str(replies[2]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(receipt["authoritative_completion"], false);
    assert!(role(RoleOperation::ProposeTransition {
        operation_id: "forbidden-transition".into(),
        phase: "implementation".into(),
        evidence: vec!["role cannot approve".into()],
    })
    .await
    .is_err());
    std::env::set_var("AGENTPANE_ROLE_TOKEN", "stale-role-token");
    assert!(role(RoleOperation::ContextRole).await.is_err());
    assert!(role(RoleOperation::Context).await.is_err());
    assert!(control::request(
        &std::path::PathBuf::from(environment("AJ_T10_CONTROL_SOCKET")),
        &ControlRequest::Status,
    )
    .await
    .is_err());
    std::fs::write(environment("AJ_T10_DESCENDANT_READY"), b"ready").unwrap();
    for _ in 0..500 {
        if std::path::Path::new(&environment("AJ_T10_DESCENDANT_RELEASE")).exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("T10 descendant release was not observed");
}

fn t10_manual_duration_seconds() -> u64 {
    std::env::var("AJ_T10_MANUAL_SECONDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|seconds| (70..=180).contains(seconds))
        .unwrap_or(120)
}

fn t10_manual_timestamp_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

fn t10_manual_terminal_size() -> Option<(u16, u16)> {
    use std::os::fd::AsRawFd;

    let mut size = unsafe { std::mem::zeroed::<libc::winsize>() };
    if unsafe { libc::ioctl(std::io::stdout().as_raw_fd(), libc::TIOCGWINSZ, &mut size) } != 0
        || size.ws_row == 0
        || size.ws_col == 0
    {
        return None;
    }
    Some((size.ws_row, size.ws_col))
}

struct T10ManualTerminalInput {
    file: std::fs::File,
    original_flags: libc::c_int,
    original_termios: Option<libc::termios>,
}

impl T10ManualTerminalInput {
    fn open() -> std::io::Result<Self> {
        use std::os::fd::{AsRawFd, FromRawFd};

        // This must be a new open-file description: dup(stdin) would share
        // O_NONBLOCK with the PTY's stdout/stderr in the synthetic fixture.
        let opened = unsafe {
            libc::open(
                b"/dev/tty\0".as_ptr().cast(),
                libc::O_RDWR | libc::O_CLOEXEC,
            )
        };
        if opened < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let file = unsafe { std::fs::File::from_raw_fd(opened) };
        let fd = file.as_raw_fd();
        if unsafe { libc::isatty(fd) } != 1 {
            return Err(std::io::Error::other(
                "manual attachment input is not a controlling terminal",
            ));
        }
        let original_flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if original_flags < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if unsafe { libc::fcntl(fd, libc::F_SETFL, original_flags | libc::O_NONBLOCK) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            file,
            original_flags,
            original_termios: None,
        })
    }

    fn raw_child() -> std::io::Result<Self> {
        use std::os::fd::AsRawFd;

        let mut terminal = Self::open()?;
        let mut original = unsafe { std::mem::zeroed::<libc::termios>() };
        if unsafe { libc::tcgetattr(terminal.file.as_raw_fd(), &mut original) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        terminal.original_termios = Some(original);
        let mut raw = original;
        // Canonical mode translates CR and buffers paste; only the fixture child changes it.
        unsafe { libc::cfmakeraw(&mut raw) };
        if unsafe { libc::tcsetattr(terminal.file.as_raw_fd(), libc::TCSANOW, &raw) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(terminal)
    }
}

impl Drop for T10ManualTerminalInput {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;

        if let Some(original) = &self.original_termios {
            let _ = unsafe { libc::tcsetattr(self.file.as_raw_fd(), libc::TCSANOW, original) };
        }
        let _ = unsafe { libc::fcntl(self.file.as_raw_fd(), libc::F_SETFL, self.original_flags) };
    }
}

// HOME and PATH are process-wide. Hold this while a test replaces them with its own probes.
static PROVIDER_ENVIRONMENT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct PtyFixtureCleanup {
    root: std::path::PathBuf,
    socket_dir: Option<std::path::PathBuf>,
    original_home: Option<std::ffi::OsString>,
    original_codex_home: Option<std::ffi::OsString>,
    original_path: Option<std::ffi::OsString>,
    supervisor: Option<Supervisor>,
    sessions: Vec<String>,
    releases: Vec<std::path::PathBuf>,
    shutdown: Option<tokio::sync::watch::Sender<bool>>,
    listeners: Vec<tokio::task::AbortHandle>,
    retain_files: bool,
}

impl Drop for PtyFixtureCleanup {
    fn drop(&mut self) {
        for release in &self.releases {
            let _ = std::fs::write(release, b"release");
        }
        if let Some(supervisor) = &self.supervisor {
            for check in 0..200 {
                let _ = supervisor.reconcile();
                if supervisor.active_session_ids().is_ok_and(|active| {
                    self.sessions
                        .iter()
                        .all(|session| !active.contains(session))
                }) {
                    break;
                }
                if check == 100 {
                    for session in &self.sessions {
                        let _ = supervisor.interrupt(session);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        if let Some(shutdown) = &self.shutdown {
            let _ = shutdown.send(true);
        }
        for listener in &self.listeners {
            listener.abort();
        }
        for (key, original) in [
            ("HOME", &self.original_home),
            ("CODEX_HOME", &self.original_codex_home),
            ("PATH", &self.original_path),
        ] {
            match original {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        if !self.retain_files {
            let _ = std::fs::remove_dir_all(&self.root);
            if let Some(socket_dir) = &self.socket_dir {
                let _ = std::fs::remove_dir_all(socket_dir);
            }
        }
    }
}

async fn t10_wait_for_marker(path: &std::path::Path) {
    for _ in 0..500 {
        if path.exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("T10 marker was not observed: {}", path.display());
}

async fn t10_pty_failure_child(mode: &str) {
    use std::io::Read;

    let provider = match mode {
        "dropped_enter" | "never_stop" => Provider::Codex,
        "failure_without_stop" | "permission_prompt" => Provider::Claude,
        _ => panic!("unknown fixed T10 child mode"),
    };
    let directory = std::path::PathBuf::from(environment("AJ_T10_CASE_DIR"));
    let mut terminal = T10ManualTerminalInput::raw_child().unwrap();
    let mut events = vec!["SessionStart", "UserPromptSubmit"];
    match mode {
        "dropped_enter" => events.push("Stop"),
        "failure_without_stop" => events.push("StopFailure"),
        "permission_prompt" => events.push("Notification"),
        "never_stop" => {}
        _ => unreachable!(),
    }
    let mut receipts = Vec::new();
    for event in events {
        if directory.join("release").exists() {
            return;
        }
        let mut payload = serde_json::json!({"hook_event_name":event,
            "session_id":environment("AJ_T10_NATIVE_ID"),"cwd":environment("AJ_T10_CWD")});
        match event {
            "UserPromptSubmit" => payload["prompt"] = "initial fixture turn".into(),
            "StopFailure" => payload["error"] = "authentication_failed".into(),
            "Notification" => payload["notification_type"] = "permission_prompt".into(),
            _ => {}
        }
        let receipt = role(RoleOperation::Hook {
            envelope: HookEnvelope { provider, payload },
        })
        .await
        .unwrap();
        assert_eq!(receipt["recorded"], true);
        assert_eq!(receipt["native_identity_candidate"], true);
        assert_eq!(receipt["event_name"], event);
        assert_eq!(
            receipt["provenance"],
            "managed_process_group_untrusted_payload"
        );
        if event == "Stop" {
            assert_eq!(receipt["safe_idle_boundary"], true);
        }
        receipts.push(receipt);
    }
    std::fs::write(
        directory.join("ready.tmp"),
        serde_json::to_vec(&receipts).unwrap(),
    )
    .unwrap();
    std::fs::rename(directory.join("ready.tmp"), directory.join("ready")).unwrap();
    let mut buffer = [0_u8; 4096];
    if mode == "dropped_enter" {
        let mut input = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !input.contains(&b'\r') {
            if directory.join("release").exists() {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "guidance Enter was not received"
            );
            match terminal.file.read(&mut buffer) {
                Ok(0) => panic!("fixture PTY closed before guidance"),
                Ok(count) => input.extend_from_slice(&buffer[..count]),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("fixture input failed: {error}"),
            }
            assert!(input.len() < 64 * 1024);
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        std::fs::write(directory.join("input.tmp"), &input).unwrap();
        std::fs::rename(directory.join("input.tmp"), directory.join("input")).unwrap();
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !directory.join("pass-complete").exists() {
        if directory.join("release").exists() {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "parent step did not complete"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // The acknowledgment follows the completed app step and a bounded input drain.
    let mut extra = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut quiet_since = std::time::Instant::now();
    while quiet_since.elapsed() < std::time::Duration::from_millis(200) {
        if directory.join("release").exists() {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "fixture input never became quiet"
        );
        match terminal.file.read(&mut buffer) {
            Ok(0) => panic!("fixture PTY closed before acknowledgment"),
            Ok(count) => {
                extra.extend_from_slice(&buffer[..count]);
                quiet_since = std::time::Instant::now();
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("fixture input drain failed: {error}"),
        }
        assert!(extra.len() < 64 * 1024);
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    std::fs::write(directory.join("extra.tmp"), &extra).unwrap();
    std::fs::rename(directory.join("extra.tmp"), directory.join("extra")).unwrap();
    t10_wait_for_marker(&directory.join("release")).await;
}

fn repository_and_worktree(root: &std::path::Path) -> (RepositoryInfo, std::path::PathBuf) {
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("tracked"), "fixture\n").unwrap();
    for arguments in [
        ["init", "-q", "-b", "main"].as_slice(),
        &["add", "--", "tracked"],
        &[
            "-c",
            "user.useConfigOnly=true",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-qm",
            "fixture",
        ],
    ] {
        let mut git = std::process::Command::new("git");
        git.current_dir(&project).args(arguments);
        for (key, _) in std::env::vars_os() {
            if key.as_encoded_bytes().starts_with(b"GIT_") {
                git.env_remove(key);
            }
        }
        // Git diagnostics can include the configured identity.
        assert!(
            git.output().unwrap().status.success(),
            "fixture Git {} failed",
            arguments[0]
        );
    }
    let repository = workspace::inspect(&project).unwrap();
    let worktree = root.join("worktree");
    workspace::create_detached_worktree(&repository, &worktree, &repository.head).unwrap();
    (repository, worktree)
}

// `launched` handles the recorded command when the parent marks the launch. Anything else is refused.
fn install_role_probe(root: &std::path::Path, name: &str, version: &str, launched: &str) {
    use std::os::unix::fs::PermissionsExt;

    let path = root.join("provider-version-probes").join(name);
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\nif [ \"$#\" -eq 1 ] && [ \"$1\" = \"--version\" ]; then\n  printf '%s\\n' '{version}'\n  exit 0\nfi\n{launched}\nprintf '%s\\n' 'Host-test fixture refuses provider execution.' >&2\nexit 64\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn marked_test_child(marker: &str, test: &str) -> String {
    let child = providers::shell_quote(&std::env::current_exe().unwrap().to_string_lossy());
    format!("if [ \"${marker}\" = \"1\" ]; then\n  exec {child} --exact {test} --nocapture\nfi")
}

fn install_t10_role_children(root: &std::path::Path) {
    let launched = marked_test_child("AJ_T10_ROOT", "t10_role_auth_hook_and_human_boundary");
    for (name, version) in [
        ("codex", providers::codex::EXACT_CODEX_VERSION),
        ("claude", providers::claude::EXACT_CLAUDE_VERSION),
    ] {
        install_role_probe(root, name, version, &launched);
    }
}

fn insert_ready_workspace(
    database: &rusqlite::Connection,
    attempt: &str,
    repository: &RepositoryInfo,
    worktree: &std::path::Path,
) {
    database.execute(
        "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
         VALUES(?1||'-workspace',?1,?2,?3,?4,?4,json_object('workspace_mode','isolated_worktree','workspace_ownership','owned_worktree'),'ready',?5,?5)",
        rusqlite::params![attempt, repository.identity, worktree.to_string_lossy(), repository.head, chrono::Utc::now().to_rfc3339()],
    ).unwrap();
}

// These local PTY children exercise the host, without running a provider.
// Bind the actual child image to an embedded role contract in the disposable
// session, just as a managed launch records its executable and policy.
fn reserve_local_pty_role(
    database: &rusqlite::Connection,
    session: &str,
    generation: &str,
    epoch: &str,
    cell: Option<&str>,
    config: &mut LaunchConfig,
) {
    config.compatibility = Some(
        agentpane::provider_compatibility::BundleSet::embedded()
            .resolve(config.provider, &config.executable_version, config.role)
            .unwrap(),
    );
    let identity = providers::capability_identity(config).unwrap();
    database.execute(
        "INSERT INTO sessions(id,role_generation_id,provider,validation_cell,status,launch_config_json,
            executable_version,transcript_epoch,capability_key,capability_identity_json,created_at,updated_at)
         VALUES(?1,?2,?3,?4,'launch_reserved',?5,?6,?7,?8,?9,?10,?10)",
        rusqlite::params![
            session, generation, config.provider.to_string(), cell,
            serde_json::to_string(config).unwrap(), config.executable_version, epoch,
            providers::capability_identity_key(&identity).unwrap(),
            serde_json::to_string(&identity).unwrap(), chrono::Utc::now().to_rfc3339(),
        ],
    ).unwrap();
}

async fn t10_pty_failure_cases(
    app: &Application,
    paths: &InstancePaths,
    store: &Store,
    repository: &RepositoryInfo,
    worktree: &std::path::Path,
    cleanup: &mut PtyFixtureCleanup,
) {
    let database = rusqlite::Connection::open(&paths.database).unwrap();
    database.pragma_update(None, "foreign_keys", true).unwrap();
    for mode in [
        "dropped_enter",
        "failure_without_stop",
        "never_stop",
        "permission_prompt",
    ] {
        let directory = cleanup.root.join(mode);
        std::fs::create_dir_all(&directory).unwrap();
        cleanup.releases.push(directory.join("release"));
        let session = uuid::Uuid::new_v4().to_string();
        let generation = uuid::Uuid::new_v4().to_string();
        let epoch = uuid::Uuid::new_v4().to_string();
        let native = uuid::Uuid::new_v4().to_string();
        let token = auth::issue_secret();
        let task = format!("t10-{mode}");
        let attempt = format!("{task}-attempt");
        let config_id = format!("{task}-config");
        let credential = format!("{task}-credential");
        let guidance = format!("{task}-guidance");
        let provider = if matches!(mode, "failure_without_stop" | "permission_prompt") {
            Provider::Claude
        } else {
            Provider::Codex
        };
        let mut launch = providers::prepare_role_launch(
            provider,
            RoleKind::PlanReviewer,
            "local-child",
            "none",
            worktree,
            "fixture IPC only",
            &paths.role_socket,
            &token,
            &generation,
            &session,
            None,
            &app.hooks,
            &std::env::current_exe().unwrap(),
        )
        .unwrap();
        // Only an ordinary task session can own a guidance delivery. The
        // other child processes exercise validation without accepting input.
        let accepts_guidance = mode == "dropped_enter";
        let attempt_status = if accepts_guidance {
            "running"
        } else {
            "capability_validation"
        };
        if provider == Provider::Claude || accepts_guidance {
            let now = chrono::Utc::now().to_rfc3339();
            database.execute("INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at) VALUES(?1,'t10-project',?1,'in_progress',?2,?2)", rusqlite::params![task,now]).unwrap();
            database.execute("INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at) VALUES(?1,?2,?1,'plan_review',?5,1,?4,?3,?3)", rusqlite::params![attempt,task,now,attempt_status,repository.head]).unwrap();
            database.execute("INSERT INTO config_revisions(id,attempt_id,revision,config_json,created_at) VALUES(?1,?2,1,?3,?4)", rusqlite::params![config_id,attempt,serde_json::to_string(&launch.config).unwrap(),now]).unwrap();
            database.execute("INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at) VALUES(?1,?2,'plan_reviewer',?4,1,1,'launch_reserved',?1,?3,?3)", rusqlite::params![generation,attempt,now,provider.to_string()]).unwrap();
            database.execute("INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at) VALUES(?1,?2,?3,'[\"report_hook\"]',?4)", rusqlite::params![credential,generation,auth::hash_secret(&token),now]).unwrap();
            reserve_local_pty_role(
                &database,
                &session,
                &generation,
                &epoch,
                (!accepts_guidance).then_some("T10"),
                &mut launch.config,
            );
        } else {
            let request = ValidationLaunchRequest {
                operation_id: format!("{task}-launch"),
                cell: "T10".into(),
                provider,
                role: RoleKind::PlanReviewer,
                project_path: repository.root.clone(),
                model: launch.config.model.clone(),
                effort: launch.config.effort.clone(),
                prompt: "fixture IPC only".into(),
            };
            store
                .reserve_validation(
                    &request,
                    &json_hash(&request).unwrap(),
                    "t10-project",
                    &repository.root.to_string_lossy(),
                    &repository.identity,
                    &repository.head,
                    &task,
                    &attempt,
                    &format!("{task}-context"),
                    &config_id,
                    &generation,
                    &credential,
                    &auth::hash_secret(&token),
                    &session,
                    &epoch,
                    &launch.config,
                )
                .unwrap();
        }
        insert_ready_workspace(&database, &attempt, repository, worktree);
        assert_eq!(database.query_row("SELECT status||':'||(SELECT lifecycle FROM tasks WHERE id=task_id) FROM attempts WHERE id=?1", rusqlite::params![attempt], |row| row.get::<_,String>(0)).unwrap(), format!("{attempt_status}:in_progress"));
        assert_eq!(
            database
                .query_row(
                    "SELECT queue_paused FROM projects WHERE id='t10-project'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        database.execute("INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,created_at) VALUES(?1,?2,?3,'Literal dropped Enter fixture','queued',?4)", rusqlite::params![guidance,attempt,generation,chrono::Utc::now().to_rfc3339()]).unwrap();
        launch.environment.extend([
            ("AJ_T10_ROOT".into(), "1".into()),
            ("AJ_T10_FAILURE_MODE".into(), mode.into()),
            (
                "AJ_T10_CASE_DIR".into(),
                directory.to_string_lossy().into_owned(),
            ),
            ("AJ_T10_NATIVE_ID".into(), native.clone()),
            ("AJ_T10_CWD".into(), worktree.to_string_lossy().into_owned()),
        ]);
        launch.supervision_executable = env!("CARGO_BIN_EXE_agentpane").into();
        assert_eq!(launch.executable, launch.config.executable);
        assert_eq!(launch.arguments, launch.config.argv);
        cleanup.sessions.push(session.clone());
        let identity = app
            .supervisor
            .spawn(
                &session,
                &SessionOwner::RoleGeneration(generation.clone()),
                &epoch,
                &launch,
            )
            .unwrap();
        store
            .update_session_running(&session, &epoch, &serde_json::to_string(&identity).unwrap())
            .unwrap();
        t10_wait_for_marker(&directory.join("ready")).await;
        let receipts: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(directory.join("ready")).unwrap()).unwrap();
        let expected_events = match mode {
            "dropped_enter" => "SessionStart,UserPromptSubmit,Stop",
            "failure_without_stop" => "SessionStart,UserPromptSubmit,StopFailure",
            "never_stop" => "SessionStart,UserPromptSubmit",
            "permission_prompt" => "SessionStart,UserPromptSubmit,Notification",
            _ => unreachable!(),
        };
        assert_eq!(database.query_row("SELECT group_concat(event_name,',') FROM (SELECT event_name FROM hook_events WHERE session_id=?1 ORDER BY rowid)", rusqlite::params![session], |row| row.get::<_,String>(0)).unwrap(), expected_events);
        assert_eq!(database.query_row("SELECT COUNT(*) FROM hook_events WHERE session_id=?1 AND role_generation_id=?2 AND native_session_id=?3 AND peer_pid=?4 AND provenance_state='managed_process_group_untrusted_payload' AND peer_start_marker!=''", rusqlite::params![session,generation,native,identity.pid], |row| row.get::<_,i64>(0)).unwrap(), receipts.len() as i64);
        if mode == "dropped_enter" {
            assert_eq!(
                database
                    .query_row(
                        "SELECT readiness_state FROM sessions WHERE id=?1",
                        rusqlite::params![session],
                        |row| row.get::<_, String>(0)
                    )
                    .unwrap(),
                "idle_candidate"
            );
            let delivered = app.roles.deliver_guidance(&guidance).unwrap();
            assert_eq!(delivered["action"], "guidance_delivered", "{delivered}");
            assert_eq!(delivered["state"], "written_awaiting_submit");
            assert_eq!(delivered["acknowledged"], false);
            t10_wait_for_marker(&directory.join("input")).await;
            let bytes = std::fs::read(directory.join("input")).unwrap();
            assert_eq!(bytes, b"\x1b[200~Literal dropped Enter fixture\x1b[201~\r");
            assert_eq!(bytes.iter().filter(|byte| **byte == b'\r').count(), 1);
        }
        let inventory = || {
            let mut inventories = Vec::new();
            // Compare every session's ownership/launch state without racing PTY capture timestamps.
            for sql in [
                "SELECT id,role_generation_id,provider,status,launch_state,transcript_epoch,native_session_id,launch_config_json,process_identity_json,recovery_anchor_json,readiness_state,validation_cell FROM sessions ORDER BY id",
                "SELECT * FROM role_generations ORDER BY id", "SELECT * FROM launch_permits ORDER BY id",
            ] {
                let mut statement = database.prepare(sql).unwrap();
                let columns = statement.column_count();
                let rows = statement.query_map([], |row| (0..columns).map(|column| row.get(column)).collect::<rusqlite::Result<Vec<rusqlite::types::Value>>>()).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
                inventories.push(rows);
            }
            inventories
        };
        let before = inventory();
        app.supervisor.reconcile().unwrap();
        assert!(app
            .roles
            .deliver_next_for_session(&session)
            .unwrap()
            .is_none());
        let tick = app.coordinator_tick().unwrap();
        assert_eq!(tick["action"], "idle", "{mode}: {tick}");
        assert_eq!(
            inventory(),
            before,
            "{mode} changed a process/authority/reservation inventory"
        );
        std::fs::write(directory.join("pass-complete"), b"complete").unwrap();
        t10_wait_for_marker(&directory.join("extra")).await;
        assert!(
            std::fs::read(directory.join("extra")).unwrap().is_empty(),
            "{mode} sent extra input during the completed step"
        );
        let state = workflow::state(store).unwrap();
        let current = state
            .active_sessions
            .iter()
            .find(|row| row["id"] == session)
            .unwrap();
        assert_eq!(current["status"], "running");
        assert_eq!(current["role_generation_id"], generation);
        assert_eq!(current["transcript_epoch"], epoch);
        assert_eq!(current["native_session_id"], native);
        assert_eq!(
            current["readiness"],
            if mode == "dropped_enter" {
                "idle_verified"
            } else {
                "busy"
            }
        );
        assert_eq!(
            current["native_turn"]["accepted_hook_event_id"],
            receipts[1]["hook_event_id"]
        );
        assert_eq!(database.query_row("SELECT group_concat(event_name,',') FROM (SELECT event_name FROM hook_events WHERE session_id=?1 ORDER BY rowid)", rusqlite::params![session], |row| row.get::<_,String>(0)).unwrap(), expected_events);
        assert_eq!(database.query_row("SELECT status||':'||(SELECT lifecycle FROM tasks WHERE id=task_id) FROM attempts WHERE id=?1", rusqlite::params![attempt], |row| row.get::<_,String>(0)).unwrap(), format!("{attempt_status}:in_progress"));
        assert!(app
            .supervisor
            .process_group_members(&session)
            .unwrap()
            .iter()
            .any(|member| member["pid"] == identity.pid));
        assert_eq!(store.role_context(&token).unwrap().session_id, session);
        assert_eq!(
            database
                .query_row(
                    "SELECT COUNT(*) FROM role_results WHERE session_id=?1",
                    rusqlite::params![session],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        assert_eq!(
            database
                .query_row(
                    "SELECT COUNT(*) FROM recovery_records WHERE session_id=?1",
                    rusqlite::params![session],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        assert_eq!(
            database
                .query_row("SELECT COUNT(*) FROM permission_requests", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            database
                .query_row("SELECT COUNT(*) FROM permission_rules", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            database
                .query_row(
                    "SELECT COUNT(*) FROM input_leases WHERE session_id=?1 AND revoked_at IS NULL",
                    rusqlite::params![session],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        assert_eq!(
            database
                .query_row(
                    "SELECT COUNT(*) FROM input_leases WHERE session_id=?1",
                    rusqlite::params![session],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            if mode == "dropped_enter" { 1 } else { 0 }
        );
        if mode == "dropped_enter" {
            assert_eq!(database.query_row("SELECT COUNT(*) FROM input_leases WHERE session_id=?1 AND owner_id=?2 AND role_generation_id=?3 AND revoked_at IS NOT NULL AND process_identity_json=(SELECT process_identity_json FROM sessions WHERE id=?1)", rusqlite::params![session,format!("guidance:{guidance}"),generation], |row| row.get::<_,i64>(0)).unwrap(), 1);
        }
        let guidance_state: (String,bool,bool) = database.query_row("SELECT state,submitted_at IS NULL,acknowledged_at IS NULL FROM guidance_messages WHERE id=?1", rusqlite::params![guidance], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).unwrap();
        assert_eq!(
            guidance_state,
            (
                if mode == "dropped_enter" {
                    "written_awaiting_submit"
                } else {
                    "queued"
                }
                .into(),
                true,
                true
            )
        );
        if mode == "failure_without_stop" {
            assert_eq!(
                current["native_turn"]["failure"]["hook_event_id"],
                receipts[2]["hook_event_id"]
            );
            assert_eq!(
                current["native_turn"]["failure"]["kind"],
                "authentication_failed"
            );
            let hold_id = receipts[2]["provider_failure_hold_id"].as_str().unwrap();
            let held: String = database.query_row("SELECT state||':'||attribution FROM provider_failure_holds WHERE id=?1 AND session_id=?2 AND role_generation_id=?3 AND transcript_epoch=?4 AND failure_hook_event_id=?5 AND accepted_hook_event_id=?6", rusqlite::params![hold_id,session,generation,epoch,receipts[2]["hook_event_id"].as_str().unwrap(),receipts[1]["hook_event_id"].as_str().unwrap()], |row| row.get(0)).unwrap();
            assert_eq!(held, "active:arrival_order");
            assert!(state
                .attention
                .iter()
                .any(|item| item.id == format!("provider_failure_hold:{hold_id}")));
        } else if mode == "permission_prompt" {
            assert_eq!(current["native_prompt"]["kind"], "permission_prompt");
            let notification = receipts[2]["hook_event_id"].as_str().unwrap();
            assert_eq!(current["native_prompt"]["hook_event_id"], notification);
            let item = state
                .attention
                .iter()
                .find(|item| item.id == format!("native_prompt:{notification}"))
                .unwrap();
            assert_eq!(item.action.kind, AttentionActionKind::OpenAgentOutput);
            assert!(matches!(&item.target, Some(AttentionTarget::Session {
                project_id, task_id, attempt_id, session_id, role_generation_id,
            }) if project_id == "t10-project" && task_id == &task && attempt_id == &attempt
                && session_id == &session && role_generation_id == &generation));
        }
        std::fs::write(directory.join("release"), b"release").unwrap();
        for _ in 0..500 {
            app.supervisor.reconcile().unwrap();
            if store.session_json(&session).unwrap()["status"] == "exited" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(store.session_json(&session).unwrap()["status"], "exited");
        let exit: (bool,bool) = database.query_row("SELECT json_extract(exit_json,'$.success'),json_extract(exit_json,'$.process_group_quiescent') FROM sessions WHERE id=?1", rusqlite::params![session], |row| Ok((row.get(0)?,row.get(1)?))).unwrap();
        assert_eq!(
            exit,
            (true, true),
            "{mode} did not exit cleanly after fixture release"
        );
        assert!(app
            .supervisor
            .process_group_members(&session)
            .unwrap()
            .is_empty());
    }
}

fn t10_manual_transcript_has_final(
    transcripts: &std::path::Path,
    session: &str,
) -> anyhow::Result<bool> {
    const FINAL_MARKER: &[u8] = b"AJ_T10_FINAL ";

    let mut cursor = (None, 0_u64);
    let mut suffix = Vec::new();
    loop {
        let page = agentpane::transcript::read_frames(
            transcripts,
            session,
            cursor.0.as_deref(),
            cursor.1,
            512 * 1024,
        )?;
        for frame in &page.frames {
            if frame.gap || frame.encoding != "base64" {
                continue;
            }
            suffix.extend(base64::engine::general_purpose::STANDARD.decode(&frame.data)?);
            if suffix
                .windows(FINAL_MARKER.len())
                .any(|window| window == FINAL_MARKER)
            {
                return Ok(true);
            }
            if suffix.len() >= FINAL_MARKER.len() {
                let retained = FINAL_MARKER.len().saturating_sub(1);
                suffix.drain(..suffix.len() - retained);
            }
        }
        let next = (page.next_epoch, page.next_sequence);
        if !page.has_more {
            return Ok(false);
        }
        if next == cursor {
            anyhow::bail!("manual attachment transcript cursor did not advance");
        }
        cursor = next;
    }
}

async fn t10_manual_attachment_root() {
    use std::io::{Read, Write};

    let stop = std::path::PathBuf::from(environment("AJ_T10_MANUAL_STOP"));
    let deadline_millis: u128 = environment("AJ_T10_MANUAL_DEADLINE_MILLIS")
        .parse()
        .unwrap();
    let mut input_terminal = T10ManualTerminalInput::open().unwrap();
    let mut stdout = std::io::stdout().lock();
    writeln!(
        stdout,
        "AJ_T10_SYNTHETIC_READY pid={} stream_bytes_per_second=16384 initial_idle_seconds=80",
        std::process::id()
    )
    .unwrap();
    stdout.flush().unwrap();
    let mut input = [0_u8; 4096];
    let mut stream_sequence = 0_u64;
    let mut observation_sequence = 0_u64;
    let mut last_size = None;
    let mut next_stream = std::time::Instant::now() + std::time::Duration::from_secs(80);
    let reason = loop {
        let now_millis = t10_manual_timestamp_millis();
        if stop.exists() {
            break "sentinel";
        }
        if now_millis >= deadline_millis {
            break "deadline";
        }
        if std::time::Instant::now() >= next_stream {
            stream_sequence += 1;
            let prefix = format!(
                "AJ_T10_STREAM sequence={stream_sequence} emitted_unix_ms={now_millis} bytes=2048 "
            );
            let mut frame = prefix.into_bytes();
            frame.resize(2047, b'.');
            frame.push(b'\n');
            stdout.write_all(&frame).unwrap();
            stdout.flush().unwrap();
            next_stream += std::time::Duration::from_millis(125);
        }
        for _ in 0..4 {
            match input_terminal.file.read(&mut input) {
                Ok(0) => break,
                Ok(count) => {
                    observation_sequence += 1;
                    writeln!(
                        stdout,
                        "AJ_T10_INPUT_ECHO sequence={observation_sequence} observed_unix_ms={} data_base64={}",
                        t10_manual_timestamp_millis(),
                        base64::engine::general_purpose::STANDARD.encode(&input[..count])
                    )
                    .unwrap();
                    stdout.flush().unwrap();
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("T10 manual terminal input read failed: {error}"),
            }
        }
        let size = t10_manual_terminal_size();
        if size != last_size {
            last_size = size;
            if let Some((rows, cols)) = size {
                observation_sequence += 1;
                writeln!(
                    stdout,
                    "AJ_T10_GEOMETRY sequence={observation_sequence} observed_unix_ms={} rows={rows} cols={cols}",
                    t10_manual_timestamp_millis()
                )
                .unwrap();
                stdout.flush().unwrap();
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    writeln!(
        stdout,
        "AJ_T10_FINAL sequence={} observed_unix_ms={} reason={reason}",
        stream_sequence + 1,
        t10_manual_timestamp_millis()
    )
    .unwrap();
    stdout.flush().unwrap();
}

async fn t10_manual_attachment_fixture(
    app: &Application,
    paths: &InstancePaths,
    store: &Store,
    session: &str,
    provider_pid: u32,
    duration_seconds: u64,
) {
    let stop = paths.runtime.join("t10-manual-stop");
    let cleanup = paths.runtime.join("t10-manual-cleanup");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(duration_seconds);
    println!(
        "AJ_T10_MANUAL_READY data_dir={} session_id={session} pid={provider_pid} stop_marker=run/t10-manual-stop",
        paths.root.display()
    );
    let mut stop_requested = false;
    let mut next_reconciliation = std::time::Instant::now();
    loop {
        let now = std::time::Instant::now();
        if now >= next_reconciliation {
            app.supervisor.reconcile().unwrap();
            next_reconciliation = now + std::time::Duration::from_secs(1);
            let evidence = store.session_json(session).unwrap();
            if evidence["status"].as_str() == Some("exited")
                && evidence["capture_state"].as_str() == Some("complete")
            {
                let final_marker =
                    t10_manual_transcript_has_final(&paths.transcripts, session).unwrap();
                let clean_exit = evidence["exit"]["success"].as_bool() == Some(true);
                if !final_marker || !clean_exit {
                    println!(
                        "AJ_T10_MANUAL_FINAL_DRAIN_REJECTED session_id={session} final_marker={final_marker} clean_exit={clean_exit} data_dir={}",
                        paths.root.display()
                    );
                    panic!("T10 manual attachment fixture rejected a non-final or non-clean provider exit");
                }
                println!("AJ_T10_MANUAL_FINAL_DRAIN_READY session_id={session}");
                let grace = std::time::Instant::now() + std::time::Duration::from_secs(20);
                while !cleanup.exists() && std::time::Instant::now() < grace {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                return;
            }
        }
        if !stop_requested && (stop.exists() || std::time::Instant::now() >= deadline) {
            std::fs::write(&stop, b"stop").unwrap();
            stop_requested = true;
            println!("AJ_T10_MANUAL_STOP_REQUESTED session_id={session}");
        }
        if stop_requested
            && std::time::Instant::now() >= deadline + std::time::Duration::from_secs(20)
        {
            panic!("T10 manual attachment fixture did not reach final-drain synchronization");
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

const COMPLETED_PTY_SCRIPT: &str = "i=0; while [ ! -f \"$1\" ]; do
                 i=$((i + 1)); [ \"$i\" -lt 200 ] || exit 27; sleep 0.02
             done
             printf 'FINAL_PTY_OUTPUT\\n'; exit 23";

/// The caller holds `PROVIDER_ENVIRONMENT` until the returned cleanup is dropped.
fn settling_role_fixture(prefix: &str) -> (PtyFixtureCleanup, RepositoryInfo, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let root = std::fs::canonicalize(root).unwrap();
    let cleanup = PtyFixtureCleanup {
        root: root.clone(),
        socket_dir: None,
        original_home: std::env::var_os("HOME"),
        original_codex_home: std::env::var_os("CODEX_HOME"),
        original_path: std::env::var_os("PATH"),
        supervisor: None,
        sessions: vec!["s".into()],
        releases: vec![root.join("release")],
        shutdown: None,
        listeners: Vec::new(),
        retain_files: false,
    };
    // The fixture commit needs the configured Git identity, which the synthetic home hides.
    let (repository, worktree) = repository_and_worktree(&root);
    install_synthetic_codex_home(&root);
    provider_cli::install_codex_version_probe(&root);
    let descendant = marked_test_child(
        "AJ_SETTLING_ROOT",
        "service_requested_stop_allows_exact_descendant_to_settle",
    );
    install_role_probe(
        &root,
        "codex",
        providers::codex::EXACT_CODEX_VERSION,
        &format!(
            "{descendant}\nif [ -n \"$AJ_SETTLING_PTY_RELEASE\" ]; then\n  set -- \"$AJ_SETTLING_PTY_RELEASE\"\n  {COMPLETED_PTY_SCRIPT}\nfi"
        ),
    );
    (cleanup, repository, worktree)
}

fn prepare_settling_manager(
    database: &rusqlite::Connection,
    paths: &InstancePaths,
    root: &std::path::Path,
    repository: &RepositoryInfo,
    worktree: &std::path::Path,
    token: &str,
) -> PreparedLaunch {
    database.execute(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
         VALUES('p','p',?1,?2,?3,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
        rusqlite::params![repository.root.to_string_lossy(), repository.identity, repository.head],
    ).unwrap();
    database.execute_batch(
        "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
           VALUES('t','p','t','in_progress','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
           SELECT 'a','t','c','planning',base_revision,1,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z' FROM projects WHERE id='p';
         INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
           VALUES('g','a','manager','codex',1,1,'launch_reserved','authority','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
         INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
           SELECT 'claim','t','a',repository_identity,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z' FROM projects WHERE id='p';",
    ).unwrap();
    database.execute(
        "INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
         VALUES('credential','g',?1,'[\"report_result\"]','2026-01-01T00:00:00Z')",
        rusqlite::params![auth::hash_secret(token)],
    ).unwrap();
    insert_ready_workspace(database, "a", repository, worktree);
    let agentpane = std::path::Path::new(env!("CARGO_BIN_EXE_agentpane"));
    let mut launch = providers::prepare_role_launch(
        Provider::Codex,
        RoleKind::Manager,
        "inert-local",
        "none",
        worktree,
        "fixture only",
        &paths.role_socket,
        token,
        "g",
        "s",
        None,
        &providers::install_hook_assets(paths, agentpane).unwrap(),
        agentpane,
    )
    .unwrap();
    launch.environment.extend([
        ("AJ_SETTLING_ROOT".into(), "1".into()),
        (
            "AJ_SETTLING_READY".into(),
            root.join("ready").to_string_lossy().into_owned(),
        ),
        (
            "AJ_SETTLING_RELEASE".into(),
            root.join("release").to_string_lossy().into_owned(),
        ),
    ]);
    launch
}

async fn service_requested_stop_crosses_settling_deadline() {
    let (mut cleanup, repository, worktree) = settling_role_fixture("agentpane-settling-deadline");
    let root = cleanup.root.clone();
    let paths = InstancePaths::resolve(Some(root.join("instance"))).unwrap();
    paths.create().unwrap();
    cleanup.socket_dir = Some(paths.socket_dir.clone());
    let store = Store::open(&paths.database).unwrap();
    let database = rusqlite::Connection::open(&paths.database).unwrap();
    let supervisor = Supervisor::new(store.clone(), paths.transcripts.clone());
    cleanup.supervisor = Some(supervisor.clone());
    let mut launch = prepare_settling_manager(
        &database,
        &paths,
        &root,
        &repository,
        &worktree,
        "settling-deadline-token",
    );
    reserve_local_pty_role(&database, "s", "g", "epoch", None, &mut launch.config);
    let identity = supervisor
        .spawn(
            "s",
            &SessionOwner::RoleGeneration("g".into()),
            "epoch",
            &launch,
        )
        .unwrap();
    store
        .update_session_running("s", "epoch", &serde_json::to_string(&identity).unwrap())
        .unwrap();
    for _ in 0..200 {
        if root.join("ready").exists() && supervisor.process_group_members("s").unwrap().len() > 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    supervisor.interrupt("s").unwrap();
    for _ in 0..100 {
        supervisor.reconcile().unwrap();
        if supervisor
            .process_group_members("s")
            .unwrap()
            .iter()
            .all(|member| member["pid"] != identity.pid)
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!supervisor.process_group_members("s").unwrap().is_empty());
    assert!(store.role_context("settling-deadline-token").is_err());
    let before_deadline: (String, String, i64, String, bool, bool) = database
        .query_row(
            "SELECT s.status,t.attention,
                (SELECT COUNT(*) FROM recovery_records WHERE session_id=s.id),c.state,
                s.exit_json IS NULL,rc.revoked_at IS NOT NULL
         FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
         JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
         JOIN claims c ON c.attempt_id=a.id
         JOIN role_credentials rc ON rc.role_generation_id=g.id WHERE s.id='s'",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(
        before_deadline,
        (
            "interrupt_requested".into(),
            "none".into(),
            0,
            "running".into(),
            true,
            true
        )
    );
    let capacity = agentpane::workflow::state(&store).unwrap().resources["capacity"].clone();
    assert_eq!(capacity["occupied_global"], 1);
    assert_eq!(capacity["occupied_by_provider"]["codex"], 1);
    assert_eq!(capacity["occupied_managers_by_provider"]["codex"], 1);
    for _ in 0..400 {
        supervisor.reconcile().unwrap();
        if store.session_json("s").unwrap()["status"] == "recovery_required" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let recovered: (String, String, i64, String, bool, String, String) = database.query_row(
        "SELECT s.status,t.attention,
                (SELECT COUNT(*) FROM recovery_records WHERE session_id=s.id AND state='attention_required'),
                c.state,s.exit_json IS NULL,s.launch_state,s.readiness_state
         FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
         JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
         JOIN claims c ON c.attempt_id=a.id WHERE s.id='s'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?)),
    ).unwrap();
    assert_eq!(
        recovered,
        (
            "recovery_required".into(),
            "needs_recovery".into(),
            1,
            "unknown".into(),
            true,
            "delivery_unknown".into(),
            "unknown".into()
        )
    );
    assert!(!supervisor.process_group_members("s").unwrap().is_empty());
    let detail: serde_json::Value = serde_json::from_str(&database.query_row(
        "SELECT detail_json FROM recovery_records WHERE session_id='s' AND state='attention_required'",
        [],
        |row| row.get::<_, String>(0),
    ).unwrap()).unwrap();
    assert_eq!(detail["kind"], "provider_delivery_unknown");
    assert!(detail["reason"]
        .as_str()
        .unwrap()
        .contains("exact recorded descendant generation"));
    std::fs::write(root.join("release"), b"release").unwrap();
    for _ in 0..200 {
        supervisor.reconcile().unwrap();
        if supervisor.process_group_members("s").unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(supervisor.process_group_members("s").unwrap().is_empty());
    cleanup.supervisor = None;
    drop(supervisor);
    drop(store);
    drop(database);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn service_requested_stop_allows_exact_descendant_to_settle() {
    if std::env::var("AJ_SETTLING_DESCENDANT").as_deref() == Ok("1") {
        std::fs::write(environment("AJ_SETTLING_READY"), b"ready").unwrap();
        for _ in 0..500 {
            if std::path::Path::new(&environment("AJ_SETTLING_RELEASE")).exists() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("settling release was not observed");
    }
    if std::env::var("AJ_SETTLING_ROOT").as_deref() == Ok("1") {
        use std::os::unix::process::CommandExt;
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "service_requested_stop_allows_exact_descendant_to_settle",
                "--nocapture",
            ])
            .env("AJ_SETTLING_DESCENDANT", "1");
        unsafe {
            command.pre_exec(|| {
                (libc::setpgid(0, 0) == 0)
                    .then_some(())
                    .ok_or_else(std::io::Error::last_os_error)
            });
        }
        let _child = command.spawn().unwrap();
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    }
    let _environment = PROVIDER_ENVIRONMENT.lock().await;
    let (mut cleanup, repository, worktree) = settling_role_fixture("agentpane-settling");
    let root = cleanup.root.clone();
    let paths = InstancePaths::resolve(Some(root.join("instance"))).unwrap();
    paths.create().unwrap();
    cleanup.socket_dir = Some(paths.socket_dir.clone());
    let store = Store::open(&paths.database).unwrap();
    let database = rusqlite::Connection::open(&paths.database).unwrap();
    let supervisor = Supervisor::new(store.clone(), paths.transcripts.clone());
    cleanup.supervisor = Some(supervisor.clone());
    let mut launch = prepare_settling_manager(
        &database,
        &paths,
        &root,
        &repository,
        &worktree,
        "settling-token",
    );
    let startup = root.join("startup");
    std::fs::create_dir(&startup).unwrap();
    use std::io::{Read, Write};
    use std::os::unix::process::CommandExt;

    struct StartupWrapper(std::process::Child);
    impl Drop for StartupWrapper {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            if matches!(self.0.try_wait(), Ok(None)) {
                let leader = self.0.id() as libc::pid_t;
                // The unreaped child still owns this isolated group during assertion unwinding.
                if unsafe { libc::getpgid(leader) } == leader {
                    unsafe { libc::killpg(leader, libc::SIGKILL) };
                }
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }

    let receipt_path = startup.join("startup-wrapper-receipt.json");
    let mut wrapper = StartupWrapper(
        std::process::Command::new(&launch.supervision_executable)
            .arg("internal-launch")
            .arg("--anchor")
            .arg(&receipt_path)
            .args(["--executable", "/bin/sh", "--", "-c"])
            .arg(
                r"printf 'REAL_WRAPPER_STARTUP_STDOUT\n'
printf 'REAL_WRAPPER_STARTUP_ERROR\n' >&2
printf 'started\n' >> wrapper-startup-count
IFS= read -r release || exit 24
exit 23
",
            )
            .current_dir(&startup)
            .process_group(0)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    );
    // Hold the child alive until the real wrapper has published its generation anchors.
    let startup_deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let spawned: serde_json::Value = loop {
        if let Some(status) = wrapper.0.try_wait().unwrap() {
            panic!("held wrapper exited before startup receipt: {status}");
        }
        assert!(
            std::time::Instant::now() < startup_deadline,
            "the held child must have a real wrapper receipt within 10 seconds"
        );
        match std::fs::read(&receipt_path) {
            Ok(bytes) => break serde_json::from_slice(&bytes).unwrap(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("cannot read wrapper startup receipt: {error}"),
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    assert_eq!(spawned["state"], "provider_spawned", "{spawned}");
    assert_eq!(spawned["leader"]["pid"], wrapper.0.id());
    assert_eq!(spawned["leader"]["process_group_id"], wrapper.0.id());
    assert_eq!(
        spawned["provider"]["process_group_id"],
        spawned["leader"]["process_group_id"]
    );
    assert_eq!(
        spawned["provider"]["boot_identity"],
        spawned["leader"]["boot_identity"]
    );
    for anchor in ["leader", "provider"] {
        assert!(!spawned[anchor]["native_start_marker"]
            .as_str()
            .unwrap()
            .is_empty());
        assert!(!spawned[anchor]["boot_identity"]
            .as_str()
            .unwrap()
            .is_empty());
    }
    wrapper
        .0
        .stdin
        .take()
        .unwrap()
        .write_all(b"release\n")
        .unwrap();
    let mut wrapper_exit = None;
    for _ in 0..200 {
        if let Some(status) = wrapper.0.try_wait().unwrap() {
            wrapper_exit = Some(status);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        wrapper_exit.expect("released wrapper must exit").code(),
        Some(23)
    );
    let mut stdout = String::new();
    let mut stderr = String::new();
    wrapper
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    wrapper
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(stdout.contains("REAL_WRAPPER_STARTUP_STDOUT"), "{stdout}");
    assert!(stderr.contains("REAL_WRAPPER_STARTUP_ERROR"), "{stderr}");
    let exited: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&receipt_path).unwrap()).unwrap();
    assert_eq!(exited["state"], "provider_exited", "{exited}");
    assert_eq!(exited["exit_code"], 23);
    assert!(exited["signal"].is_null());
    assert_eq!(exited["leader"], spawned["leader"]);
    assert_eq!(exited["provider"], spawned["provider"]);
    assert_eq!(
        std::fs::read_to_string(startup.join("wrapper-startup-count")).unwrap(),
        "started\n"
    );
    assert_eq!(unsafe { libc::killpg(wrapper.0.id() as i32, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );

    database.execute_batch(
        "INSERT INTO provider_validation_batches(id,operation_id,request_hash,preview_hash,selection_json,
           max_fresh_calls,native_calls_authorized,state,created_at,updated_at)
           VALUES('startup-batch','startup-op','h','p','[]',1,1,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
         INSERT INTO provider_validation_invocations(id,batch_id,ordinal,provider,model,effort,evidence_key,
           state,created_at,updated_at)
           VALUES('startup-invocation','startup-batch',0,'codex','inert-local','none','startup-key',
             'reserved','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
         INSERT INTO sessions(id,role_generation_id,provider_validation_invocation_id,provider,status,
           launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
           VALUES('startup-session',NULL,'startup-invocation','codex','launch_reserved','{}','fixture',
             '00000000-0000-4000-8000-000000000004','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
    ).unwrap();
    let mut short_launch = launch.clone();
    short_launch.executable = "/bin/sh".into();
    short_launch.config.executable = short_launch.executable.clone();
    short_launch.config.cwd = startup.clone();
    short_launch.environment.clear();
    short_launch.arguments = vec![
        "-c".into(),
        r"printf 'REAL_WRAPPER_STARTUP_STDOUT\n'
printf 'REAL_WRAPPER_STARTUP_ERROR\n' >&2
printf 'started\n' >> startup-count
exit 23
"
        .into(),
    ];
    // This child may exit either before or after the supervisor verifies its live identity.
    let group = match supervisor.spawn(
        "startup-session",
        &SessionOwner::ProviderValidationInvocation("startup-invocation".into()),
        "00000000-0000-4000-8000-000000000004",
        &short_launch,
    ) {
        Err(failure) => {
            assert!(matches!(
                failure,
                agentpane::supervisor::SpawnFailure::DeliveryUnknown { .. }
            ));
            assert!(!failure.reason().contains("not rooted"), "{failure}");
            store
                .mark_session_delivery_ambiguous("startup-session", failure.reason())
                .unwrap();
            let failed: (String, String, bool) = database
                .query_row(
                    "SELECT status,capture_state,exit_json IS NULL FROM sessions WHERE id='startup-session'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
            assert_eq!(failed, ("recovery_required".into(), "failed".into(), true));
            let held: (String, bool, i64) = database
                .query_row(
                    "SELECT i.state,s.process_identity_json IS NULL,
                        (SELECT COUNT(*) FROM provider_validation_invocations)
                     FROM provider_validation_invocations i JOIN sessions s
                       ON s.provider_validation_invocation_id=i.id WHERE s.id='startup-session'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
            assert_eq!(held, ("delivery_unknown".into(), true, 1));
            match failure {
                agentpane::supervisor::SpawnFailure::DeliveryUnknown {
                    process_group_id, ..
                } => process_group_id.expect("the local PTY wrapper must expose its process group"),
                _ => unreachable!(),
            }
        }
        Ok(process) => {
            let process_json = serde_json::to_string(&process).unwrap();
            store
                .update_session_running(
                    "startup-session",
                    "00000000-0000-4000-8000-000000000004",
                    &process_json,
                )
                .unwrap();
            for _ in 0..200 {
                supervisor.reconcile().unwrap();
                let complete: bool = database
                    .query_row(
                        "SELECT status='exited' AND capture_state='complete'
                         FROM sessions WHERE id='startup-session'",
                        [],
                        |row| row.get(0),
                    )
                    .unwrap();
                if complete {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let settled: (String, String, String, String, String) = database
                .query_row(
                    "SELECT status,capture_state,process_identity_json,transcript_epoch,exit_json
                     FROM sessions WHERE id='startup-session'",
                    [],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .unwrap();
            assert_eq!(settled.0, "exited");
            assert_eq!(settled.1, "complete");
            assert_eq!(settled.2, process_json);
            assert_eq!(settled.3, "00000000-0000-4000-8000-000000000004");
            let exit: serde_json::Value = serde_json::from_str(&settled.4).unwrap();
            assert_eq!(exit["code"], 23);
            assert_eq!(exit["success"], false);
            assert_eq!(exit["app_stop_requested"], false);
            assert_eq!(exit["process_group_quiescent"], true);
            let invocation: (String, i64) = database
                .query_row(
                    "SELECT state,(SELECT COUNT(*) FROM provider_validation_invocations)
                     FROM provider_validation_invocations WHERE id='startup-invocation'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(invocation, ("running".into(), 1));
            process.process_group_id
        }
    };
    let page = agentpane::transcript::read_history_page(
        &paths.transcripts,
        "startup-session",
        "00000000-0000-4000-8000-000000000004",
        0,
        64 * 1024,
    )
    .unwrap();
    assert!(page.frames.iter().all(|frame| {
        frame.epoch == "00000000-0000-4000-8000-000000000004"
            && !frame.gap
            && frame.encoding == "base64"
    }));
    let output = page
        .frames
        .iter()
        .flat_map(|frame| {
            base64::engine::general_purpose::STANDARD
                .decode(&frame.data)
                .unwrap()
        })
        .collect::<Vec<_>>();
    let output = String::from_utf8(output).unwrap();
    assert!(output.contains("REAL_WRAPPER_STARTUP_STDOUT"), "{output}");
    assert!(output.contains("REAL_WRAPPER_STARTUP_ERROR"), "{output}");
    assert!(store
        .mark_session_spawning(
            "startup-session",
            "00000000-0000-4000-8000-000000000004",
            "boot"
        )
        .is_err());
    let mut absent = false;
    for _ in 0..200 {
        if unsafe { libc::killpg(group, 0) } == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            absent = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(absent, "startup process group {group} remains observable");
    assert_eq!(
        std::fs::read_to_string(short_launch.config.cwd.join("startup-count")).unwrap(),
        "started\n"
    );
    reserve_local_pty_role(
        &database,
        "s",
        "g",
        "00000000-0000-4000-8000-000000000003",
        None,
        &mut launch.config,
    );
    let identity = supervisor
        .spawn(
            "s",
            &SessionOwner::RoleGeneration("g".into()),
            "00000000-0000-4000-8000-000000000003",
            &launch,
        )
        .unwrap();
    store
        .update_session_running(
            "s",
            "00000000-0000-4000-8000-000000000003",
            &serde_json::to_string(&identity).unwrap(),
        )
        .unwrap();
    for _ in 0..200 {
        if root.join("ready").exists() && supervisor.process_group_members("s").unwrap().len() > 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    supervisor.interrupt("s").unwrap();
    for _ in 0..100 {
        supervisor.reconcile().unwrap();
        if supervisor
            .process_group_members("s")
            .unwrap()
            .iter()
            .all(|member| member["pid"] != identity.pid)
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let remaining = supervisor.process_group_members("s").unwrap();
    assert!(!remaining.is_empty());
    assert!(remaining.iter().all(|member| member["pid"] != identity.pid));
    assert!(store.role_context("settling-token").is_err());
    let settling: (String, String, i64, String) = database.query_row(
        "SELECT s.status,t.attention,(SELECT COUNT(*) FROM recovery_records WHERE session_id=s.id),c.state FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id JOIN claims c ON c.attempt_id=a.id WHERE s.id='s'", [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).unwrap();
    assert_eq!(
        settling,
        (
            "interrupt_requested".into(),
            "none".into(),
            0,
            "running".into()
        )
    );
    std::fs::write(root.join("release"), b"release").unwrap();
    for _ in 0..200 {
        supervisor.reconcile().unwrap();
        let session = store.session_json("s").unwrap();
        if session["status"] == "exited" && session["capture_state"] == "complete" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let exited = store.session_json("s").unwrap();
    assert_eq!(exited["status"], "exited");
    assert_eq!(exited["capture_state"], "complete");
    let output = agentpane::transcript::read_history_page(
        &paths.transcripts,
        "s",
        "00000000-0000-4000-8000-000000000003",
        0,
        64 * 1024,
    )
    .unwrap();
    assert!(output.frames.iter().any(|frame| {
        frame.epoch == "00000000-0000-4000-8000-000000000003"
            && !frame.gap
            && frame.encoding == "base64"
    }));
    assert_eq!(exited["exit"]["process_group_quiescent"], true);
    assert_eq!(
        database
            .query_row(
                "SELECT COUNT(*) FROM recovery_records WHERE session_id='s'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    completed_local_ptys_are_released(&store, &database, &supervisor, &launch, &startup).await;
    cleanup.supervisor = None;
    drop(supervisor);
    drop(store);
    drop(database);
    std::fs::remove_dir_all(root).unwrap();
    drop(cleanup);
    service_requested_stop_crosses_settling_deadline().await;
}

async fn completed_local_ptys_are_released(
    store: &Store,
    database: &rusqlite::Connection,
    supervisor: &Supervisor,
    role_launch: &PreparedLaunch,
    folder: &std::path::Path,
) {
    // One role and one validation run exercise both PTY owners in sequence.
    for ordinal in 1..=2 {
        let id = || uuid::Uuid::new_v4().to_string();
        let (session, epoch, owner_id) = (id(), id(), id());
        let release = folder.join(format!("{session}.release"));
        let mut launch = role_launch.clone();
        launch.environment.clear();
        let owner = if ordinal % 2 == 0 {
            database.execute(
                "INSERT INTO provider_validation_batches(id,operation_id,request_hash,preview_hash,selection_json,
                     max_fresh_calls,native_calls_authorized,state,created_at,updated_at)
                 VALUES(?1,?1,'fixture','fixture','[]',1,1,'running','now','now')",
                [&owner_id],
            ).unwrap();
            database.execute(
                "INSERT INTO provider_validation_invocations(id,batch_id,ordinal,provider,model,effort,evidence_key,state,created_at,updated_at)
                 VALUES(?1,?1,0,'codex','inert-local','none',?1,'reserved','now','now')",
                [&owner_id],
            ).unwrap();
            launch.executable = "/bin/sh".into();
            launch.config.executable = launch.executable.clone();
            launch.config.cwd = folder.to_path_buf();
            launch.arguments = vec![
                "-c".into(),
                COMPLETED_PTY_SCRIPT.into(),
                "fixture".into(),
                release.to_string_lossy().into_owned(),
            ];
            SessionOwner::ProviderValidationInvocation(owner_id.clone())
        } else {
            database.execute(
                "INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                 VALUES(?1,'a','manager','codex',?2,1,'launch_reserved',?1,'now','now')",
                rusqlite::params![owner_id, ordinal + 1],
            ).unwrap();
            launch.environment.push((
                "AJ_SETTLING_PTY_RELEASE".into(),
                release.to_string_lossy().into_owned(),
            ));
            SessionOwner::RoleGeneration(owner_id.clone())
        };
        if let Some(generation) = owner.role_generation_id() {
            reserve_local_pty_role(
                database,
                &session,
                generation,
                &epoch,
                None,
                &mut launch.config,
            );
        } else {
            database
                .execute(
                    "INSERT INTO sessions(id,provider_validation_invocation_id,provider,status,
                     launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
                 VALUES(?1,?2,'codex','launch_reserved','{}','fixture',?3,'now','now')",
                    rusqlite::params![session, owner_id, epoch],
                )
                .unwrap();
        }
        let identity = supervisor.spawn(&session, &owner, &epoch, &launch).unwrap();
        store
            .update_session_running(&session, &epoch, &serde_json::to_string(&identity).unwrap())
            .unwrap();
        let binding = owner
            .role_generation_id()
            .map(|_| supervisor.establish_attachment(&session).unwrap());
        std::fs::write(&release, b"release").unwrap();
        for _ in 0..200 {
            supervisor.reconcile().unwrap();
            let settled: bool = database
                .query_row(
                    "SELECT status='exited' AND capture_state='complete' FROM sessions WHERE id=?1",
                    [&session],
                    |row| row.get(0),
                )
                .unwrap();
            if settled {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // Reconciliation may have recorded exit just before capture completed.
        supervisor.reconcile().unwrap();
        let exit: String = database.query_row(
            "SELECT exit_json FROM sessions WHERE id=?1 AND status='exited' AND capture_state='complete'",
            [&session], |row| row.get(0),
        ).unwrap();
        let exit: serde_json::Value = serde_json::from_str(&exit).unwrap();
        assert_eq!(exit["code"], 23);
        assert_eq!(exit["process_group_quiescent"], true);
        assert!(exit["output_tail"]
            .as_str()
            .unwrap()
            .contains("FINAL_PTY_OUTPUT"));
        assert!(supervisor
            .process_group_members(&session)
            .unwrap()
            .is_empty());
        assert!(supervisor
            .interrupt(&session)
            .unwrap_err()
            .to_string()
            .contains("not attached to this service boot"));
        if let Some(binding) = binding {
            assert!(supervisor.establish_attachment(&session).is_err());
            let page = supervisor
                .attachment_transcript(&binding, None, 0, 64 * 1024)
                .unwrap();
            let bytes = page
                .frames
                .iter()
                .flat_map(|frame| {
                    base64::engine::general_purpose::STANDARD
                        .decode(&frame.data)
                        .unwrap()
                })
                .collect::<Vec<_>>();
            assert!(String::from_utf8(bytes)
                .unwrap()
                .contains("FINAL_PTY_OUTPUT"));
            let final_page = supervisor
                .attachment_transcript(
                    &binding,
                    page.next_epoch.as_deref(),
                    page.next_sequence,
                    64 * 1024,
                )
                .unwrap();
            assert!(final_page.frames.is_empty());
            assert!(!final_page.has_more);
            let mut stale = binding;
            stale.transcript_epoch = id();
            assert!(supervisor
                .attachment_transcript(&stale, None, 0, 64 * 1024)
                .is_err());
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t10_role_auth_hook_and_human_boundary() {
    if std::env::var("AJ_T10_GRANDCHILD").as_deref() == Ok("1") {
        managed_grandchild().await;
        return;
    }
    if std::env::var("AJ_T10_ROOT").as_deref() == Ok("1") {
        if let Ok(mode) = std::env::var("AJ_T10_FAILURE_MODE") {
            t10_pty_failure_child(&mode).await;
            return;
        }
        if std::env::var("AJ_T10_MANUAL_ATTACH").as_deref() == Ok("1") {
            t10_manual_attachment_root().await;
            return;
        }
        use std::os::unix::process::CommandExt;
        let root_pgid = unsafe { libc::getpgrp() };
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "t10_role_auth_hook_and_human_boundary",
                "--nocapture",
            ])
            .env("AJ_T10_GRANDCHILD", "1")
            .env("AJ_T10_ROOT_PGID", root_pgid.to_string());
        unsafe {
            command.pre_exec(|| {
                (libc::setpgid(0, 0) == 0)
                    .then_some(())
                    .ok_or_else(std::io::Error::last_os_error)
            });
        }
        let mut child = command.spawn().unwrap();
        for _ in 0..500 {
            if std::path::Path::new(&environment("AJ_T10_DESCENDANT_READY")).exists() {
                for _ in 0..500 {
                    if std::path::Path::new(&environment("AJ_T10_ROOT_RELEASE")).exists() {
                        drop(child);
                        return;
                    }
                    if let Some(status) = child.try_wait().unwrap() {
                        panic!("T10 descendant fixture exited before root release: {status}");
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                panic!("T10 root release was not observed");
            }
            if let Some(status) = child.try_wait().unwrap() {
                panic!("T10 descendant fixture exited before becoming ready: {status}");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("T10 descendant fixture did not become ready");
    }

    let _environment = PROVIDER_ENVIRONMENT.lock().await;
    let manual_attachment = std::env::var("AJ_T10_MANUAL_ATTACH").as_deref() == Ok("1");
    let root = std::env::temp_dir().join(format!(
        "agentpane-t10{}-{}",
        manual_attachment.then_some("-manual").unwrap_or_default(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir(&root).unwrap();
    let root = std::fs::canonicalize(root).unwrap();
    let original_home = std::env::var_os("HOME");
    let original_codex_home = std::env::var_os("CODEX_HOME");
    let original_path = std::env::var_os("PATH");
    let mut cleanup = PtyFixtureCleanup {
        root: root.clone(),
        socket_dir: None,
        original_home,
        original_codex_home,
        original_path,
        supervisor: None,
        sessions: Vec::new(),
        releases: vec![root.join("root-release"), root.join("descendant-release")],
        shutdown: None,
        listeners: Vec::new(),
        retain_files: manual_attachment,
    };
    // The fixture commit needs the configured Git identity, which the synthetic home hides.
    let (repository, worktree) = repository_and_worktree(&root);
    install_synthetic_codex_home(&root);
    provider_cli::install_codex_version_probe(&root);
    install_t10_role_children(&root);
    let paths = InstancePaths::resolve(Some(root.join("instance"))).unwrap();
    paths.create().unwrap();
    cleanup.socket_dir = Some(paths.socket_dir.clone());
    let store = Store::open(&paths.database).unwrap();
    let executable = std::env::current_exe().unwrap();
    let app = Application::new(
        paths.clone(),
        store.clone(),
        env!("CARGO_BIN_EXE_agentpane").into(),
    )
    .unwrap();
    cleanup.supervisor = Some(app.supervisor.clone());
    let claude_reviewer: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&app.hooks.claude_settings).unwrap()).unwrap();
    let claude_implementer: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&app.hooks.claude_implementer_settings).unwrap())
            .unwrap();
    for settings in [&claude_reviewer, &claude_implementer] {
        assert_eq!(settings["env"]["DISABLE_AUTOUPDATER"], "1");
        assert_eq!(settings["env"]["DISABLE_UPDATES"], "1");
    }
    let claude_contract = synthetic_claude_contract();
    for claude_role in [RoleKind::PlanReviewer, RoleKind::Implementer] {
        let launch = providers::prepare_role_launch_with_bundles(
            Provider::Claude,
            claude_role,
            "local-child",
            "none",
            &worktree,
            "managed update policy contract",
            &paths.role_socket,
            "claude-contract-token",
            "claude-contract-generation",
            "claude-contract-session",
            None,
            &app.hooks,
            &executable,
            &claude_contract,
        )
        .unwrap();
        for key in ["DISABLE_AUTOUPDATER", "DISABLE_UPDATES"] {
            assert_eq!(
                launch
                    .environment
                    .iter()
                    .filter(|(name, value)| name == key && value == "1")
                    .count(),
                1
            );
            assert!(launch
                .config
                .environment_keys
                .iter()
                .any(|name| name == key));
            assert_eq!(
                launch.config.security_policy["update_environment"][key],
                "1"
            );
        }
        assert!(launch.config.permission_policy.contains(
            "managed child and settings pin DISABLE_AUTOUPDATER=1 and DISABLE_UPDATES=1"
        ));
        let identity = providers::capability_identity(&launch.config).unwrap();
        let identity_key = providers::capability_identity_key(&identity).unwrap();
        let mut omitted = launch.config.clone();
        omitted
            .environment_keys
            .retain(|key| key != "DISABLE_AUTOUPDATER");
        assert_ne!(providers::capability_key(&omitted).unwrap(), identity_key);
        let mut changed = launch.config.clone();
        changed.security_policy["update_environment"]["DISABLE_UPDATES"] = serde_json::json!("0");
        assert_ne!(providers::capability_key(&changed).unwrap(), identity_key);
    }
    let configured_events = [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PermissionRequest",
        "PermissionDenied",
        "PostToolUse",
        "PostToolUseFailure",
        "Stop",
        "StopFailure",
        "SubagentStart",
        "SubagentStop",
        "SessionEnd",
    ];
    for event in configured_events {
        let expected = format!(
            "{} --event {}",
            providers::shell_quote(&app.hooks.runner.to_string_lossy()),
            providers::shell_quote(event),
        );
        assert_eq!(
            claude_reviewer["hooks"][event][0]["hooks"][0]["command"],
            expected
        );
        assert_eq!(
            claude_implementer["hooks"][event][0]["hooks"][0]["command"],
            expected
        );
    }
    let refused = providers::codex::prepare(
        RoleKind::Implementer,
        "local-child",
        "none",
        &worktree,
        "hook command contract only",
        &paths.role_socket,
        "hook-contract-token",
        "hook-contract-generation",
        "hook-contract-session",
        None,
        &app.hooks,
        &executable,
        &[],
    )
    .err()
    .expect("the legacy Codex Implementer must stay refused");
    assert!(refused
        .to_string()
        .contains("Approved commands on this Codex Implementer can leave the task folder."));
    // Synthetic bundles only expose the prior arguments. The supervisor refuses to launch them.
    let codex_launch = providers::prepare_role_launch_with_bundles(
        Provider::Codex,
        RoleKind::Implementer,
        "local-child",
        "none",
        &worktree,
        "hook command contract only",
        &paths.role_socket,
        "hook-contract-token",
        "hook-contract-generation",
        "hook-contract-session",
        None,
        &app.hooks,
        &executable,
        &claude_contract,
    )
    .unwrap();
    assert_eq!(
        codex_launch
            .arguments
            .windows(2)
            .filter(|pair| { pair[0] == "--config" && pair[1] == "approvals_reviewer=\"user\"" })
            .count(),
        1
    );
    assert_eq!(
        codex_launch.config.security_policy["approval_reviewer"],
        "user"
    );
    assert_eq!(
        codex_launch.config.security_policy["native_command_policy"]["status"],
        "unknown_unattested"
    );
    assert_eq!(
        codex_launch.config.capability_status,
        agentpane::domain::CapabilityStatus::Unverified
    );
    let codex_identity = providers::capability_identity(&codex_launch.config).unwrap();
    assert_eq!(
        codex_identity.capability_status,
        Some(agentpane::domain::CapabilityStatus::Unverified)
    );
    assert_eq!(
        codex_identity.security_policy["native_approval_ownership"],
        serde_json::json!({
            "revision":providers::codex::APPROVAL_OWNERSHIP_REVISION,
            "native_approvals":"honored",
            "new_native_requests":"existing_approval_inbox",
            "revocation_scope":"agentpane_rules_only",
        })
    );
    let codex_manager = providers::codex::prepare(
        RoleKind::Manager,
        "local-child",
        "none",
        &worktree,
        "read-only tuple contract",
        &paths.role_socket,
        "manager-contract-token",
        "manager-contract-generation",
        "manager-contract-session",
        None,
        &app.hooks,
        &executable,
        &[],
    )
    .unwrap();
    assert_eq!(
        codex_manager
            .arguments
            .windows(2)
            .filter(|pair| { pair[0] == "--config" && pair[1] == "approvals_reviewer=\"user\"" })
            .count(),
        1
    );
    assert_eq!(
        codex_manager.config.security_policy["approval_reviewer"],
        "user"
    );
    assert_eq!(
        codex_manager.config.capability_status,
        agentpane::domain::CapabilityStatus::Unverified
    );
    for event in [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PermissionRequest",
        "PostToolUse",
        "Stop",
        "Interrupt",
        "SubagentStart",
        "SubagentStop",
        "SessionEnd",
    ] {
        let hook = codex_launch
            .arguments
            .iter()
            .find(|argument| argument.starts_with(&format!("hooks.{event}=")))
            .unwrap_or_else(|| panic!("Codex launch omitted {event} hook"));
        assert!(
            hook.contains(&format!("--event {}", providers::shell_quote(event))),
            "Codex {event} hook omitted its exact trusted event: {hook}"
        );
    }
    for (provider, input) in [
        (
            "unsupported-provider",
            r#"{"hook_event_name":"PermissionRequest"}"#,
        ),
        ("codex", "{"),
        ("codex", r#"{"hook_event_name":"SessionStart"}"#),
    ] {
        let output = hook_cli(provider, "PermissionRequest", input);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            response["hookSpecificOutput"]["hookEventName"],
            "PermissionRequest"
        );
        assert_eq!(
            response["hookSpecificOutput"]["decision"]["behavior"],
            "deny"
        );
    }
    let ordinary_error = hook_cli("codex", "SessionStart", "{");
    assert!(!ordinary_error.status.success());
    assert!(
        serde_json::from_slice::<serde_json::Value>(&ordinary_error.stdout)
            .ok()
            .is_none_or(|value| value.get("hookSpecificOutput").is_none())
    );
    let token = auth::issue_secret();
    let session = uuid::Uuid::new_v4().to_string();
    let mut child = providers::codex::prepare(
        RoleKind::PlanReviewer,
        "local-child",
        "none",
        &worktree,
        "no inference",
        &paths.role_socket,
        &token,
        "0d9a4cfe-dc25-47ac-8229-ade497a2d321",
        &session,
        None,
        &app.hooks,
        &executable,
        &[],
    )
    .unwrap();
    let request = ValidationLaunchRequest {
        operation_id: "t10-launch".into(),
        cell: "L01".into(),
        provider: Provider::Codex,
        role: RoleKind::PlanReviewer,
        project_path: repository.root.clone(),
        model: "local-child".into(),
        effort: "none".into(),
        prompt: "no inference".into(),
    };
    store
        .reserve_validation(
            &request,
            &json_hash(&request).unwrap(),
            "t10-project",
            &repository.root.to_string_lossy(),
            &repository.identity,
            &repository.head,
            "t10-task",
            "t10-attempt",
            "t10-context",
            "t10-config",
            "0d9a4cfe-dc25-47ac-8229-ade497a2d321",
            "t10-credential",
            &auth::hash_secret(&token),
            &session,
            "9c53a030-f42e-4b95-a2bc-e5b709d29b25",
            &child.config,
        )
        .unwrap();
    insert_ready_workspace(
        &rusqlite::Connection::open(&paths.database).unwrap(),
        "t10-attempt",
        &repository,
        &worktree,
    );

    let control_listener = control::bind(&app).unwrap();
    let role_listener = task_cli::bind(&app).unwrap();
    let (shutdown, _) = tokio::sync::watch::channel(false);
    cleanup.shutdown = Some(shutdown.clone());
    let control_task = tokio::spawn(control::serve_bound(
        app.clone(),
        shutdown.clone(),
        serde_json::json!({"instance_id":"t10"}),
        control_listener,
    ));
    let role_task = tokio::spawn(task_cli::serve_bound(
        app.clone(),
        role_listener,
        shutdown.subscribe(),
    ));
    cleanup.listeners = vec![control_task.abort_handle(), role_task.abort_handle()];
    let manual_duration_seconds = if manual_attachment {
        t10_manual_duration_seconds()
    } else {
        0
    };
    let manual_stop = paths.runtime.join("t10-manual-stop");
    cleanup.releases.push(manual_stop.clone());
    let manual_deadline_millis =
        t10_manual_timestamp_millis() + u128::from(manual_duration_seconds) * 1000;
    child.environment.extend([
        ("AJ_T10_ROOT".into(), "1".into()),
        ("AJ_T10_CWD".into(), worktree.to_string_lossy().into_owned()),
        (
            "AJ_T10_CONTROL_SOCKET".into(),
            paths.control_socket.to_string_lossy().into_owned(),
        ),
        (
            "AJ_T10_DESCENDANT_READY".into(),
            root.join("descendant-ready").to_string_lossy().into_owned(),
        ),
        (
            "AJ_T10_DESCENDANT_RELEASE".into(),
            root.join("descendant-release")
                .to_string_lossy()
                .into_owned(),
        ),
        (
            "AJ_T10_ROOT_RELEASE".into(),
            root.join("root-release").to_string_lossy().into_owned(),
        ),
        (
            "AJ_T10_MANUAL_ATTACH".into(),
            manual_attachment.then_some("1").unwrap_or_default().into(),
        ),
        (
            "AJ_T10_MANUAL_STOP".into(),
            manual_stop.to_string_lossy().into_owned(),
        ),
        (
            "AJ_T10_MANUAL_DEADLINE_MILLIS".into(),
            manual_deadline_millis.to_string(),
        ),
    ]);
    child.supervision_executable = env!("CARGO_BIN_EXE_agentpane").into();
    assert_eq!(child.executable, child.config.executable);
    assert_eq!(child.arguments, child.config.argv);
    cleanup.sessions.push(session.clone());
    let identity = app
        .supervisor
        .spawn(
            &session,
            &SessionOwner::RoleGeneration("0d9a4cfe-dc25-47ac-8229-ade497a2d321".into()),
            "9c53a030-f42e-4b95-a2bc-e5b709d29b25",
            &child,
        )
        .unwrap();
    assert_ne!(identity.process_group_id, unsafe { libc::getpgrp() });
    let (anchor_json, provider_pid): (String, i64) = {
        let connection = rusqlite::Connection::open_with_flags(
            &paths.database,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        connection.query_row(
            "SELECT s.recovery_anchor_json,sp.pid FROM sessions s JOIN session_processes sp ON sp.session_id=s.id WHERE s.id=?1 AND sp.native_start_marker=?2",
            rusqlite::params![session, identity.native_start_marker],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
    };
    let leader: agentpane::domain::ProcessGenerationAnchor =
        serde_json::from_str(&anchor_json).unwrap();
    assert_eq!(leader.pid as i32, identity.process_group_id);
    assert_ne!(leader.pid, identity.pid);
    assert_eq!(provider_pid as u32, identity.pid);
    store
        .update_session_running(
            &session,
            "9c53a030-f42e-4b95-a2bc-e5b709d29b25",
            &serde_json::to_string(&identity).unwrap(),
        )
        .unwrap();

    if manual_attachment {
        t10_manual_attachment_fixture(
            &app,
            &paths,
            &store,
            &session,
            identity.pid,
            manual_duration_seconds,
        )
        .await;
    } else {
        let marker = root.join("descendant-ready");
        t10_wait_for_marker(&marker.with_extension("listed")).await;
        let inventory = || async {
            control::request(
                &paths.control_socket,
                &ControlRequest::CapabilityInspect {
                    session_id: session.clone(),
                },
            )
            .await
            .unwrap()
            .result["role_tool_inventory"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(inventory().await, "listed");
        let (lease, _) = app
            .supervisor
            .acquire_input(&session, "t10-operator", 30)
            .unwrap();
        // A disconnect or background release cannot activate the listed helper.
        app.supervisor.release_input(&session, &lease).unwrap();
        assert_eq!(inventory().await, "listed");
        let (lease, _) = app
            .supervisor
            .acquire_input(&session, "t10-operator", 30)
            .unwrap();
        let release = ControlRequest::CapabilityReleaseInput {
            session_id: session.clone(),
            lease,
        };
        control::request(&paths.control_socket, &release)
            .await
            .unwrap();
        assert_eq!(inventory().await, "keyboard_returned");
        app.supervisor
            .acquire_input(&session, "t10-shortcut-unavailable", 30)
            .unwrap();
        assert_eq!(inventory().await, "listed");
        let instance = paths.root.clone();
        let role_session = session.clone();
        tokio::task::spawn_blocking(move || {
            let hand_back = |options: &[&str]| {
                std::process::Command::new(env!("CARGO_BIN_EXE_agentpane"))
                    .args(["capability", "--data-dir"])
                    .arg(&instance)
                    .args(["return-keyboard", "--session", &role_session])
                    .args(options)
                    .output()
                    .unwrap()
            };
            let stale = hand_back(&["--expected-epoch", &uuid::Uuid::new_v4().to_string()]);
            assert!(!stale.status.success());
            assert!(String::from_utf8_lossy(&stale.stderr).contains("session changed"));
            let matching = ["--expected-epoch", "9c53a030-f42e-4b95-a2bc-e5b709d29b25"];
            for (options, expected) in [
                (matching.as_slice(), "Returned keyboard control"),
                ([].as_slice(), "already has keyboard control"),
            ] {
                let result = hand_back(options);
                assert!(
                    result.status.success(),
                    "{}",
                    String::from_utf8_lossy(&result.stderr)
                );
                assert!(String::from_utf8_lossy(&result.stdout).contains(expected));
            }
        })
        .await
        .unwrap();
        assert_eq!(inventory().await, "keyboard_returned");
        std::fs::write(marker.with_extension("returned"), b"returned").unwrap();
        t10_wait_for_marker(&marker).await;
        let diagnostics = app.diagnostics.read_sanitized(100).unwrap();
        for code in ["role.ipc.rejected", "control.ipc.rejected"] {
            assert!(diagnostics.iter().any(|event| event["event_code"] == code));
        }
        let inspected = control::request(
            &paths.control_socket,
            &ControlRequest::CapabilityInspect {
                session_id: session.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(inspected.result["role_tool_inventory"], "disconnected");
        let evidence = store.session_evidence_json(&session).unwrap();
        assert_eq!(
            (
                evidence["hook_events"].as_i64().unwrap(),
                evidence["role_results"].as_i64().unwrap()
            ),
            (1, 1)
        );
        assert!(!evidence["authoritative_completion"].as_bool().unwrap());
        let state = workflow::state(&store).unwrap();
        assert_ne!(state.tasks[0].lifecycle, "done");
        let human = app
            .execute_human_command(&HumanCommand::SetRoleSettings {
                operation_id: "human-separate".into(),
                task_id: "t10-task".into(),
                role: RoleKind::PlanReviewer,
                expected_version: 1,
                config: RoleOverride {
                    provider: Provider::Codex,
                    model: "human-setting".into(),
                    effort: "none".into(),
                },
            })
            .unwrap();
        assert_eq!(human.state, "settings_pending_next_invocation");
        let observation = rusqlite::Connection::open_with_flags(
            &paths.database,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        std::fs::write(root.join("root-release"), b"release").unwrap();

        for _ in 0..500 {
            app.supervisor.reconcile().unwrap();
            let status: String = observation
                .query_row(
                    "SELECT status FROM sessions WHERE id=?1",
                    rusqlite::params![session],
                    |row| row.get(0),
                )
                .unwrap();
            if status == "recovery_required" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let (recovery_state, live_descendants, recovery_records, recovery_detail): (
        String,
        i64,
        i64,
        String,
    ) = observation.query_row(
            "SELECT s.status,
                    (SELECT COUNT(*) FROM session_processes sp WHERE sp.session_id=s.id AND sp.pid!=?2),
                    (SELECT COUNT(*) FROM recovery_records r WHERE r.session_id=s.id AND r.state='attention_required'),
                    (SELECT detail_json FROM recovery_records r WHERE r.session_id=s.id AND r.state='attention_required' LIMIT 1)
             FROM sessions s WHERE s.id=?1",
            rusqlite::params![session, identity.pid],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
        assert_eq!(recovery_state, "recovery_required");
        assert!(live_descendants > 0);
        assert_eq!(recovery_records, 1);
        assert!(recovery_detail.contains("provider root exited"));
        assert!(app
            .supervisor
            .process_group_members(&session)
            .unwrap()
            .iter()
            .any(|member| member["pid"].as_u64() != Some(u64::from(identity.pid))));
        assert!(app.supervisor.interrupt(&session).is_err());
        let cancel_version: i64 = observation
            .query_row("SELECT version FROM tasks WHERE id='t10-task'", [], |row| {
                row.get(0)
            })
            .unwrap();
        app.execute_human_command(&HumanCommand::Control {
            operation_id: "t10-cancel-with-surviving-descendant".into(),
            task_id: "t10-task".into(),
            expected_version: cancel_version,
            action: "cancel".into(),
            payload: serde_json::json!({}),
        })
        .unwrap();
        let pending_cancel = app.coordinator_tick().unwrap();
        assert_eq!(pending_cancel["action"], "recovery_required_for_cancel");
        assert_eq!(
            pending_cancel["public_resolution"],
            "resolve_recovery_cancel"
        );
        std::fs::write(root.join("descendant-release"), b"release").unwrap();
        let mut verified_quiescent = false;
        for _ in 0..500 {
            if agentpane::recovery::verify_attempt_quiescent(&store, "t10-attempt").is_ok() {
                verified_quiescent = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(verified_quiescent);
        assert!(app
            .supervisor
            .process_group_members(&session)
            .unwrap()
            .is_empty());
        let version: i64 = observation
            .query_row("SELECT version FROM tasks WHERE id='t10-task'", [], |row| {
                row.get(0)
            })
            .unwrap();
        let recovered = app
            .execute_human_command(&HumanCommand::ResolveRecovery {
                operation_id: "t10-root-gone-descendant-cancel".into(),
                task_id: "t10-task".into(),
                attempt_id: "t10-attempt".into(),
                recovery_id: observation.query_row("SELECT id FROM recovery_records WHERE attempt_id='t10-attempt' AND session_id=?1 AND state='attention_required' ORDER BY created_at DESC, rowid DESC LIMIT 1", rusqlite::params![session], |row| row.get::<_, String>(0)).unwrap(),
                session_id: Some(session.clone()),
                expected_version: version,
                decision: "cancel".into(),
                evidence: "exact recorded descendant generation exited before cancellation".into(),
            })
            .unwrap();
        assert_eq!(recovered.state, "recovery_cancelled");
        assert_eq!(
        observation.query_row(
                "SELECT state FROM controls WHERE requested_operation_id='t10-cancel-with-surviving-descendant'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "cancelled"
    );

        for _ in 0..100 {
            if !app
                .supervisor
                .active_session_ids()
                .unwrap()
                .contains(&session)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(!app
            .supervisor
            .active_session_ids()
            .unwrap()
            .contains(&session));
        t10_pty_failure_cases(&app, &paths, &store, &repository, &worktree, &mut cleanup).await;
    }
    let _ = shutdown.send(true);
    control_task.await.unwrap().unwrap();
    role_task.await.unwrap().unwrap();
    drop(app);
    drop(store);
    if manual_attachment {
        println!(
            "AJ_T10_MANUAL_EVIDENCE_RETAINED data_dir={}",
            paths.root.display()
        );
    }
}
