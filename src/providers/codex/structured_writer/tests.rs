use super::*;
use std::{fs, os::unix::net::UnixListener};
impl Server {
    async fn check(
        &mut self,
        scope: &SingleAgentReadScope,
        base: &Path,
        read_only: bool,
    ) -> Result<()> {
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
            "approvalPolicy":"never","approvalsReviewer":"user"}}))
            .await?;
        if read_only {
            ensure!(
                thread["sandbox"] == json!({"type":"readOnly","networkAccess":true}),
                "Unexpected read-only sandbox: {}",
                thread["sandbox"]
            );
            ensure!(
                thread["thread"]["ephemeral"] == true && thread["thread"]["turns"] == json!([])
            );
        } else {
            validate_thread(&thread, cwd, None, true)?;
        }
        for (id, command, allow) in [
            ("read", json!(["/bin/cat", cwd.join("source")]), true),
            (
                "owned",
                json!(["/usr/bin/touch", cwd.join("owned")]),
                !read_only,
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
                result["exitCode"] == if allow { 0 } else { 1 }
                    && result["stdout"] == if id == "read" { "source" } else { "" },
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
        ensure!(
            cwd.join("owned").try_exists()? != read_only && !base.join("outside").try_exists()?
        );
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires installed Codex 0.177.4 and macOS sandbox, no model turn"]
async fn local_policy() -> Result<()> {
    check_installed_policy(false).await
}

#[tokio::test]
#[ignore = "read-only capability experiment on Codex 0.177.4, no model turn or TRIP admission"]
async fn local_read_only_policy() -> Result<()> {
    check_installed_policy(true).await
}

async fn check_installed_policy(read_only: bool) -> Result<()> {
    let (executable, version) =
        crate::providers::executable_and_version(crate::domain::Provider::Codex)?;
    ensure!(version == VERSION, "Expected {VERSION}");
    let base = Path::new(".local").canonicalize()?.join(format!(
        "cw-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..10]
    ));
    fs::create_dir(&base)?;
    let outcome = timeout(
        Duration::from_secs(35),
        probe(&base, &executable, read_only),
    )
    .await;
    fs::remove_dir_all(&base)?;
    outcome.context("Codex policy test deadline")?
}

async fn probe(base: &Path, executable: &Path, read_only: bool) -> Result<()> {
    let home = base.join("home");
    fs::create_dir(&home)?;
    let worktree = base.join("service/artifacts/worktrees/sample");
    fs::create_dir_all(&worktree)?;
    fs::write(worktree.join("source"), "source")?;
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
    let mut args = arguments(&scope, &socket, &Default::default())?;
    if read_only {
        let (_, control) = canonical_socket_endpoints(&socket)?;
        let writer = permission_profile(":workspace", &control, &scope.denied_roots, Some(&scope))?;
        let profile = args
            .iter_mut()
            .find(|arg| **arg == writer)
            .context("Missing writer profile")?;
        *profile = permission_profile(":read-only", &control, &scope.denied_roots, Some(&scope))?;
    }
    let mut child = Command::new(executable)
        .args(args)
        .args(["--config", "openai_base_url=\"http://127.0.0.1:0/v1\""])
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
    let result = server.check(&scope, base, read_only).await;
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

#[test]
fn structured_tool_requires_a_live_exact_call() {
    let params = json!({"threadId":"thread","turnId":"turn","callId":"a","tool":"request_reviewed_command","arguments":{"cmd":"pwd"}});
    let mut active = BTreeMap::from([(
        "a".to_string(),
        json!({"type":"dynamicToolCall","tool":"request_reviewed_command","arguments":{"cmd":"pwd"}}),
    )]);
    for key in [
        "threadId",
        "turnId",
        "callId",
        "tool",
        "arguments",
        "namespace",
    ] {
        let mut changed = params.clone();
        changed[key] = "wrong".into();
        assert!(bind_tool(&changed, "thread", "turn", &mut active).is_err());
    }
    assert_eq!(
        bind_tool(&params, "thread", "turn", &mut active).unwrap(),
        "a"
    );
    assert!(bind_tool(&params, "thread", "turn", &mut active).is_err());
}

#[test]
fn structured_writer_rejects_layered_overrides() {
    for value in [
        "[permissions.agenticjira_role]\nextends=':workspace'",
        "features.network_proxy.enabled=true",
        "shell_environment_policy.set.PATH='other'",
        "shell_environment_policy.inherit='all'",
        "model_provider='custom'",
    ] {
        assert!(validate_config(&value.parse().unwrap()).is_err());
    }
}

#[tokio::test]
#[ignore = "checks installed Codex configuration and starts an ephemeral thread without submitting a model turn"]
async fn installed_preflight() -> Result<()> {
    let (executable, version) = providers::executable_and_version(Provider::Codex)?;
    ensure!(version == VERSION, "Expected {VERSION}");
    let base = Path::new(".local")
        .canonicalize()?
        .join(format!("preflight-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&base)?;
    let outcome = timeout(Duration::from_secs(45), async {
        let account = super::super::inspect_structured_writer_account(&base, VERSION)?;
        let home = PathBuf::from(std::env::var_os("HOME").context("No HOME")?);
        let service = base.join("service");
        let worktree = service.join("artifacts/worktrees/probe");
        let repo = base.join("repository");
        let git = repo.join(".git");
        fs::create_dir_all(&worktree)?;
        fs::create_dir_all(&git)?;
        let executable_path = std::env::current_exe()?.canonicalize()?;
        let bundles = crate::provider_compatibility::BundleSet::embedded();
        let assets = providers::HookAssets {
            runner: base.join("unused"),
            claude_settings: PathBuf::new(),
            claude_implementer_settings: PathBuf::new(),
            codex_revision_hash: String::new(),
            claude_revision_hash: String::new(),
            claude_implementer_revision_hash: String::new(),
        };
        let request = SingleAgentLaunchRequest {
            purpose: crate::domain::ProfilePurpose::WorkspaceWriter,
            provider: Provider::Codex,
            model: MODEL,
            effort: "high",
            cwd: &worktree,
            service_root: &service,
            read_denials: &[repo, git],
            prompt: "preflight only",
            role_socket: &base.join("role.sock"),
            token: "unused",
            role_generation_id: "generation",
            session_id: "session",
            native_session_id: None,
            assets: &assets,
            executable_path: &executable_path,
            bundles: &bundles,
            checkout_scope: None,
        };
        let launch = providers::prepare_single_agent_launch(&request)?;
        ensure!(
            launch.identity.account_identity.is_some()
                && launch.identity.account_identity == account.account_identity
                && launch.executable == executable_path
                && launch.arguments[0] == "internal-codex-writer"
                && launch.arguments[3].is_empty(),
            "Unexpected structured writer launch"
        );
        // Exercise the release's actual arguments without forwarding the
        // bridge's role environment, wrapper arguments or final prompt.
        let mut child = Command::new(executable)
            .args(&launch.arguments[4..launch.arguments.len() - 1])
            .env_clear()
            .env("HOME", &home)
            .env("PATH", std::env::var_os("PATH").context("No PATH")?)
            .current_dir(&worktree)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut server = Server {
            input: child.stdin.take().context("stdin")?,
            output: BufReader::new(child.stdout.take().context("stdout")?),
        };
        server.start(None, &worktree, true).await?;
        drop(server);
        ensure!(
            child.wait().await?.success(),
            "Preflight exited unsuccessfully"
        );
        Ok::<_, anyhow::Error>(())
    })
    .await;
    fs::remove_dir_all(base)?;
    outcome?
}

#[test]
fn startup_accepts_only_recognized_advisories() {
    let warning = |message: &str| json!({"method":"warning","params":{"message":message}});
    assert!(passive(&warning(MULTI_AGENT_WARNING)));
    let config = |summary: &str| json!({"method":"configWarning","params":{"summary":summary}});
    assert!(passive(&config(MULTI_AGENT_WARNING)));
    assert!(!passive(&config("Unrecognized permission setting")));
    assert!(!passive(&warning("Unknown sandbox configuration")));
    assert!(!passive(&warning(&format!(
        "{MULTI_AGENT_WARNING} Another warning"
    ))));
    assert!(!passive(
        &json!({"method":"item/commandExecution/requestApproval"})
    ));
}

#[test]
fn writer_overrides_notification_and_subagent_settings() -> Result<()> {
    let base = std::env::current_dir()?;
    let scope = SingleAgentReadScope {
        worktree: base.clone(),
        denied_roots: vec![base.join("private")],
        write_denials: vec![],
        executable_read: None,
    };
    let args = arguments(&scope, &base.join("role.sock"), &Default::default())?;
    for setting in [
        "agents.enabled=false",
        "notify=[]",
        "approval_policy=\"never\"",
    ] {
        assert!(args.windows(2).any(|w| w == ["--config", setting]));
    }
    for feature in ["hooks", "multi_agent", "multi_agent_v2"] {
        assert!(args.windows(2).any(|w| w == ["--disable", feature]));
    }
    Ok(())
}

#[test]
fn writer_rejects_drift_on_resume() {
    let cwd = std::env::current_dir().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let valid = json!({
        "model":MODEL, "modelProvider":"openai", "reasoningEffort":"high",
        "approvalPolicy":"never", "approvalsReviewer":"user", "instructionSources":[],
        "cwd":cwd, "thread":{"id":id, "cwd":cwd, "ephemeral":false, "turns":[]},
        "sandbox":{"type":"workspaceWrite","writableRoots":[], "networkAccess":true,
            "excludeTmpdirEnvVar":true,"excludeSlashTmp":true}
    });
    validate_thread(&valid, &cwd, Some(&id), false).unwrap();
    for (pointer, other) in [
        ("/thread/id", json!(uuid::Uuid::new_v4())),
        ("/thread/cwd", json!("/")),
        ("/reasoningEffort", json!("low")),
        ("/model", json!("other")),
        ("/approvalPolicy", json!("on-request")),
        ("/sandbox/writableRoots", json!(["/tmp"])),
        ("/instructionSources", json!(["/unexpected"])),
    ] {
        let mut changed = valid.clone();
        *changed.pointer_mut(pointer).unwrap() = other;
        assert!(
            validate_thread(&changed, &cwd, Some(&id), false).is_err(),
            "{pointer}"
        );
    }
}

#[test]
fn writer_metadata_is_scoped_and_cannot_mask_requests_or_model_changes() {
    let notice = |event: &Value| turn_notice(event, "thread", "turn");
    for (method, extra) in [
        ("turn/moderationMetadata", json!({"metadata":{}})),
        ("model/verification", json!({"verifications":[]})),
        (
            "model/safetyBuffering/updated",
            json!({"model": MODEL, "showBufferingUi":true}),
        ),
    ] {
        let mut frame = json!({"method":method,"params":extra});
        frame["params"]["threadId"] = "thread".into();
        frame["params"]["turnId"] = "turn".into();
        assert!(notice(&frame));
        assert!(!turn_notice(&frame, "thread", "previous"));
        assert!(!turn_notice(&frame, "another", "turn"));
        frame["id"] = 17.into();
        assert!(!notice(&frame) && !passive(&frame));
    }
    let params =
        json!({"threadId":"thread","turnId":"turn","model":"different","showBufferingUi":true});
    for method in [
        "model/safetyBuffering/updated",
        "model/rerouted",
        "thread/settings/updated",
        "item/commandExecution/requestApproval",
        "item/permissions/requestApproval",
        "turn/completed",
        "serverRequest/resolved",
        "unknown",
    ] {
        let frame = json!({"method":method,"params":params});
        assert!(!notice(&frame) && !passive(&frame), "{method}");
    }
}

#[test]
fn unsupported_writer_notifications_identify_the_method_without_payload_text() {
    let frame = json!({"method":"model/rerouted","params":{"message":"private"}});
    assert_eq!(event_label(&frame), "model/rerouted");
    for name in ["", "unsafe\nmessage", "escape\u{1b}[31m", &"x".repeat(97)] {
        assert_eq!(event_label(&json!({"method":name})), "<invalid method>");
    }
}

#[test]
fn patch_update_requires_an_active_file_change_on_this_turn() {
    let mut active = BTreeMap::from([
        ("file".to_owned(), json!({"type":"fileChange"})),
        ("command".to_owned(), json!({"type":"commandExecution"})),
    ]);
    let update = json!({"threadId":"thread","turnId":"turn","itemId":"file","changes":[]});
    validate_patch_update(&update, "thread", "turn", &active).unwrap();
    for (key, value) in [
        ("threadId", "wrong"),
        ("turnId", "earlier"),
        ("itemId", "command"),
        ("changes", "invalid"),
    ] {
        let mut stale = update.clone();
        stale[key] = value.into();
        assert!(
            validate_patch_update(&stale, "thread", "turn", &active).is_err(),
            "{key}"
        );
    }
    active.remove("file");
    assert!(validate_patch_update(&update, "thread", "turn", &active).is_err());
}
