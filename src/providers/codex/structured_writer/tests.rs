use super::*;
use std::{fs, os::unix::net::UnixListener};

#[tokio::test]
#[ignore = "requires the reviewed Codex release and macOS sandbox, no model turn"]
async fn local_policy() -> Result<()> {
    check_installed_policy(false).await
}

#[tokio::test]
#[ignore = "requires Codex 0.179.0 and macOS sandbox, no model turn"]
async fn original_writer_policy() -> Result<()> {
    let (executable, version) = providers::executable_and_version(Provider::Codex)?;
    ensure!(version == "codex-cli 0.179.0", "Expected Codex 0.179.0");
    check_local_policy(&executable, "0.179.0", LocalPolicy::OriginalWriter).await
}

#[test]
fn original_writer_probe_keeps_system_servers_disabled_and_policy_unchanged() {
    let args = [
        "app-server",
        "--stdio",
        "--strict-config",
        "--config",
        "permissions.agentpane_role={}",
        "--config",
        "mcp_servers={system_tool={enabled=false},user_tool={enabled=false}}",
    ]
    .map(String::from);
    let local = direct::check_arguments(&args, &BTreeSet::from(["system_tool".into()])).unwrap();
    assert_eq!(local[..6], args[..6]);
    let parsed = local[6].parse::<toml::Value>().unwrap();
    let servers = parsed["mcp_servers"].as_table().unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers["system_tool"]["enabled"].as_bool(), Some(false));
    assert!(direct::check_arguments(&args[..6], &BTreeSet::new()).is_err());
}

#[test]
fn original_writer_needs_a_current_write_and_every_os_denial() {
    let targets = json!([{"access":"read"},{"access":"connect"}]);
    let reply = |nonce: &str, denials: Value| {
        json!({"exitCode":0, "stderr":"", "stdout": json!({
            "read_write_nonce":nonce, "denials":denials
        }).to_string()})
    };
    let valid = reply("current", json!([1, 13]));
    direct::check_result(&valid, "current", &targets).unwrap();
    let mut warning = valid.clone();
    warning["stderr"] = "python3: error: couldn't create cache file '/var/folders/aa/bb/T/xcrun_db-q9yB' (errno=Operation not permitted)\n".into();
    direct::check_result(&warning, "current", &targets).unwrap();
    warning["stderr"] = "Operation not permitted".into();
    assert!(direct::check_result(&warning, "current", &targets).is_err());
    let mut failure = valid.clone();
    failure["exitCode"] = 1.into();
    assert!(direct::check_result(&failure, "current", &targets).is_err());
    assert!(direct::check_result(&valid, "prior", &targets).is_err());
    for invalid in [
        json!([]),
        json!([1]),
        json!([1, 2]),
        json!([0, 13]),
        json!([1, 13, 1]),
    ] {
        assert!(direct::check_result(&reply("current", invalid), "current", &targets).is_err());
    }
}

#[tokio::test]
#[ignore = "read-only check on the reviewed Codex release, no model turn or TRIP admission"]
async fn local_read_only_policy() -> Result<()> {
    check_installed_policy(true).await
}

async fn check_installed_policy(read_only: bool) -> Result<()> {
    let (executable, version) = providers::executable_and_version(Provider::Codex)?;
    check_policy(&executable, reviewed_release(&version)?.number(), read_only).await
}

fn reviewed_release(version: &str) -> Result<StructuredRelease> {
    ensure!(
        super::super::STRUCTURED_VERSIONS.contains(&version),
        "Expected a reviewed Codex CLI"
    );
    StructuredRelease::parse(version).context("Unknown Codex bridge version")
}

#[test]
fn package_helpers_are_required_beside_the_resolved_cli() -> Result<()> {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let root = Path::new(".local").join(format!("codex-package-{}", uuid::Uuid::new_v4()));
    let bin = root.join("bin");
    fs::create_dir_all(&bin)?;
    fs::write(bin.join("codex"), b"")?;
    let link = root.join("codex");
    symlink("bin/codex", &link)?;
    let versions = ["codex-cli 0.177.4", "codex-cli 0.178.0"];
    require_structured_package(&link, super::super::EXACT_CODEX_VERSION)?;
    for name in ["codex-code-mode-host", "codex-exec-server"] {
        let helper = bin.join(name);
        for version in versions {
            let error = require_structured_package(&link, version)
                .unwrap_err()
                .to_string();
            assert!(error.contains(name) && error.contains("complete matching macOS package"));
        }
        fs::write(&helper, b"")?;
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o600))?;
        assert!(require_structured_package(&link, versions[0])
            .unwrap_err()
            .to_string()
            .contains(name));
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700))?;
    }
    for version in versions {
        require_structured_package(&link, version)?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

fn candidate() -> Result<(PathBuf, String)> {
    let executable = PathBuf::from(
        std::env::var_os("AGENTPANE_CODEX_CANDIDATE").context("Set AGENTPANE_CODEX_CANDIDATE")?,
    );
    ensure!(
        executable.is_absolute() && executable.is_file(),
        "Expected an absolute path to the candidate Codex binary"
    );
    let release = std::env::var("AGENTPANE_CODEX_CANDIDATE_VERSION")?;
    ensure!(
        release.split('.').count() == 3
            && release
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())),
        "Expected a stable candidate version such as 0.178.0"
    );
    Ok((executable.canonicalize()?, release))
}

#[tokio::test]
#[ignore = "explicit candidate binary on macOS, no model turns or admission"]
async fn candidate_policy() -> Result<()> {
    let (executable, release) = candidate()?;
    check_policy(&executable, &release, false)
        .await
        .context("Writer policy")?;
    check_policy(&executable, &release, true)
        .await
        .context("Read-only policy")
}

#[tokio::test]
#[ignore = "checks an explicit Codex candidate in temporary workspaces without starting model turns"]
async fn candidate_local_compatibility() -> Result<()> {
    let (executable, release) = candidate()?;
    tokio::task::spawn_blocking(move || {
        let installation = providers::ProviderInstallation {
            provider: Provider::Codex,
            executable: providers::provider_fingerprint(Provider::Codex, &executable)?,
            executable_version: format!("codex-cli {release}"),
        };
        for scope in ["diagnostics", "trip:manager"] {
            super::super::check_local_compatibility(&installation, scope).context(scope)?;
        }
        Ok(())
    })
    .await?
}

async fn check_policy(executable: &Path, release: &str, read_only: bool) -> Result<()> {
    let policy = if read_only {
        LocalPolicy::Reviewer
    } else {
        LocalPolicy::Writer
    };
    check_local_policy(executable, release, policy).await
}

async fn check_local_policy(executable: &Path, release: &str, policy: LocalPolicy) -> Result<()> {
    fs::create_dir_all(".local")?;
    let ultra = policy == LocalPolicy::Reviewer
        && release == ULTRA_VERSION.trim_start_matches("codex-cli ");
    for effort in ["high", "medium"]
        .into_iter()
        .chain(ultra.then_some("ultra"))
    {
        let base = Path::new(".local").canonicalize()?.join(format!(
            "cw-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..10]
        ));
        fs::create_dir(&base)?;
        let outcome = probe_at_effort(&base, executable, release, policy, effort).await;
        fs::remove_dir_all(&base)?;
        outcome.with_context(|| format!("Testing {effort} effort"))?;
    }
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
    let mut shell = vec![
        "--config".to_owned(),
        super::super::supervised_shell(),
        "--config".to_owned(),
        "allow_login_shell=false".to_owned(),
    ];
    assert!(super::super::supervised_shell_matches(&shell));
    shell.extend([
        "--config".to_owned(),
        "shell_environment_policy.set.GIT_ALLOW_PROTOCOL='file'".to_owned(),
    ]);
    assert!(!super::super::supervised_shell_matches(&shell));
    validate_config(&"model_provider='openai'".parse().unwrap()).unwrap();
    for value in [
        "[permissions.agentpane_role]\nextends=':workspace'",
        "[permissions.agentpane_role.filesystem]\n'/protected'='read'",
        "features.network_proxy.enabled=true",
        "features.realtime_conversation=true",
        "shell_environment_policy.set.PATH='other'",
        "shell_environment_policy.set.GIT_ALLOW_PROTOCOL='file'",
        "shell_environment_policy.inherit='all'",
        "model_provider='custom'",
        "[model_providers.custom]",
        "chatgpt_base_url='https://example.invalid'",
        "openai_base_url='https://example.invalid'",
    ] {
        assert!(validate_config(&value.parse().unwrap()).is_err(), "{value}");
    }
}

#[tokio::test]
#[ignore = "checks installed Codex configuration and starts an ephemeral thread without submitting a model turn"]
async fn installed_preflight() -> Result<()> {
    let (executable, version) = providers::executable_and_version(Provider::Codex)?;
    let release = reviewed_release(&version)?;
    let base = Path::new(".local")
        .canonicalize()?
        .join(format!("preflight-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&base)?;
    let outcome = timeout(Duration::from_secs(45), async {
        let account = super::super::inspect_structured_writer_account(&base, &version)?;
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
        server
            .start(release.version(), None, &worktree, true, Channel::Writer)
            .await?;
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
    let args = arguments(
        &scope,
        &base.join("role.sock"),
        &Default::default(),
        Channel::Writer,
        "high",
    )?;
    super::super::require_git_policy(&args, &base)?;
    let mut changed = args.clone();
    let profile = changed
        .iter_mut()
        .find(|arg| arg.starts_with("permissions.agentpane_role="))
        .unwrap();
    let metadata = crate::providers::toml_string(&base.join(".git").to_string_lossy())?;
    *profile = profile.replace(
        &format!("{metadata}=\"read\""),
        &format!("{metadata}=\"write\""),
    );
    assert_ne!(args, changed);
    assert!(super::super::require_git_policy(&changed, &base).is_err());
    for setting in [
        "agents.enabled=false",
        "notify=[]",
        "approval_policy=\"never\"",
    ] {
        assert!(args.windows(2).any(|w| w == ["--config", setting]));
    }
    for feature in [
        "hooks",
        "multi_agent",
        "multi_agent_v2",
        "realtime_conversation",
    ] {
        assert!(args.windows(2).any(|w| w == ["--disable", feature]));
    }
    Ok(())
}

fn writer_thread(cwd: &Path, id: &str) -> Value {
    json!({
        "model":MODEL, "modelProvider":"openai", "reasoningEffort":"high",
        "approvalPolicy":"never", "approvalsReviewer":"user", "instructionSources":[],
        "cwd":cwd, "thread":{"id":id, "cwd":cwd, "ephemeral":false, "turns":[]},
        "sandbox":{"type":"workspaceWrite","writableRoots":[], "networkAccess":true,
            "excludeTmpdirEnvVar":true,"excludeSlashTmp":true}
    })
}

fn replay(frames: &[Value]) -> Server<Vec<u8>, std::io::Cursor<Vec<u8>>> {
    let stream: String = frames.iter().map(|frame| format!("{frame}\n")).collect();
    Server {
        input: Vec::new(),
        output: BufReader::new(std::io::Cursor::new(stream.into_bytes())),
    }
}

#[test]
fn bridge_keeps_the_reserved_package_when_the_cli_link_moves() -> Result<()> {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let root = Path::new(".local").join(format!("codex-link-{}", uuid::Uuid::new_v4()));
    let old = root.join("old/codex");
    let helper = old.with_file_name("codex-exec-server");
    let link = root.join("codex");
    fs::create_dir_all(old.parent().unwrap())?;
    fs::write(&old, "#!/bin/sh\necho codex-cli 0.178.0\n")?;
    fs::set_permissions(&old, fs::Permissions::from_mode(0o700))?;
    for name in super::super::PACKAGE_HELPERS {
        let path = old.with_file_name(name);
        fs::write(&path, b"original")?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    symlink("old/codex", &link)?;
    let pinned = providers::provider_fingerprint(Provider::Codex, &link)?;
    let argument = bridge_executable("codex-cli 0.178.0", &pinned)?;

    fs::remove_file(&link)?;
    symlink("/bin/false", &link)?;
    assert_eq!(
        resolve_bridge_executable(&argument, None)?.1.executable,
        pinned
    );
    assert!(
        resolve_bridge_executable(&bridge_executable(ORIGINAL_BRIDGE_VERSION, &pinned)?, None)
            .is_err()
    );
    fs::write(&helper, b"replaced")?;
    assert!(resolve_bridge_executable(&argument, None).is_err());
    fs::write(&helper, b"original")?;
    fs::write(
        &old,
        "#!/bin/sh\ntouch \"$0.ran\"\necho codex-cli 0.178.0\n",
    )?;
    assert!(resolve_bridge_executable(&argument, None).is_err());
    assert!(!old.with_extension("ran").exists());
    fs::remove_file(&old)?;
    assert!(resolve_bridge_executable(&argument, None).is_err());
    fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn upgrade_replay_binds_the_bridge_to_its_reserved_release() -> Result<()> {
    let original = reviewed_release(ORIGINAL_BRIDGE_VERSION)?;
    let candidate = StructuredRelease::parse("codex-cli 0.178.0").unwrap();
    let executable = providers::executable_fingerprint(&std::env::current_exe()?)?;
    let legacy = serde_json::to_string(&executable)?;
    assert_eq!(bridge_executable(original.version(), &executable)?, legacy);
    assert!(bridge_executable("codex-cli 0.178.0-beta.1", &executable).is_err());
    assert!(parse_bridge_executable(&format!(r#"["codex-cli 0.178.0-beta.1",{legacy}]"#)).is_err());

    let home = PathBuf::from(std::env::var_os("HOME").context("Missing HOME")?).join(".codex");
    for expected in [original, candidate] {
        let argument = bridge_executable(expected.version(), &executable)?;
        let (release, fingerprint) = parse_bridge_executable(&argument)?;
        assert_eq!(expected, release);
        assert_eq!(json!(fingerprint), json!(executable));
        for observed in [original, candidate] {
            let agent = format!("agentpane/{} (macOS)", observed.number());
            let mut server =
                replay(&[json!({"id":"init","result":{"userAgent":agent,"codexHome":home}})]);
            let result = server.initialize(release.number(), &home).await;
            assert_eq!(result.is_ok(), expected == observed);
        }
    }
    Ok(())
}

#[tokio::test]
async fn upgrade_replay_resume_needs_exact_release_and_idle_thread() -> Result<()> {
    let cwd = std::env::current_dir()?;
    let id = uuid::Uuid::new_v4().to_string();
    let home = PathBuf::from(std::env::var_os("HOME").context("Missing HOME")?).join(".codex");
    let release = reviewed_release(ORIGINAL_BRIDGE_VERSION)?;
    let agent = format!("agentpane/{} (macOS)", release.number());
    let mut resumed = writer_thread(&cwd, &id);
    // The 0.178.0 response can carry an opaque item revision alongside the thread.
    resumed["itemsRevision"] = json!("opaque");
    let frames = [
        json!({"id":"init","result":{"userAgent":agent,"codexHome":home}}),
        json!({"id":"thread","result":resumed}),
        json!({"method":"configWarning","params":{"summary":MULTI_AGENT_WARNING}}),
        json!({"id":"ready","result":{"thread":{"id":id,"status":{"type":"idle"}}}}),
    ];
    let mut server = replay(&frames);
    assert_eq!(
        server
            .start(release.version(), Some(&id), &cwd, false, Channel::Writer)
            .await?,
        id
    );
    let sent = serde_json::Deserializer::from_slice(&server.input)
        .into_iter::<Value>()
        .collect::<serde_json::Result<Vec<_>>>()?;
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[0]["params"]["capabilities"]["experimentalApi"], true);
    assert_eq!(sent[2]["method"], "thread/resume");
    assert_eq!(sent[2]["params"]["threadId"], id);
    assert_eq!(sent[3]["method"], "thread/read");

    let sibling = StructuredRelease::parse("codex-cli 0.178.0").unwrap();
    let mut newer = frames.clone();
    newer[0]["result"]["userAgent"] = format!("agentpane/{} (macOS)", sibling.number()).into();
    assert_eq!(
        replay(&newer)
            .start(sibling.version(), Some(&id), &cwd, false, Channel::Writer)
            .await?,
        id
    );
    assert!(replay(&newer)
        .start(release.version(), Some(&id), &cwd, false, Channel::Writer)
        .await
        .is_err());

    for (index, path, value, reason) in [
        (0, "/result/userAgent", "agentpane/0.0.0", "installation"),
        (
            1,
            "/result/approvalPolicy",
            "on-request",
            "approval settings",
        ),
        (3, "/result/thread/status/type", "active", "idle thread"),
    ] {
        let mut changed = frames.clone();
        *changed[index]
            .pointer_mut(path)
            .context("Missing fixture field")? = value.into();
        let error = replay(&changed)
            .start(release.version(), Some(&id), &cwd, false, Channel::Writer)
            .await
            .unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");
    }
    Ok(())
}

#[tokio::test]
async fn upgrade_replay_command_rejects_interruptions_and_native_approvals() -> Result<()> {
    let request = json!({"id":"run-1","method":"command/exec","params":{"command":["pwd"]}});
    let scope = Some(("thread", "turn"));
    let notice = json!({"method":"model/verification","params":{"threadId":"thread","turnId":"turn","verifications":[]}});
    let done = json!({"id":"run-1","result":{"exitCode":0}});
    let mut server = replay(&[notice.clone(), done.clone()]);
    assert_eq!(
        server.request_in_scope(request.clone(), scope).await?["exitCode"],
        0
    );
    for unexpected in [
        json!({"method":"turn/completed","params":{"threadId":"thread","turn":{"id":"turn","status":"interrupted"}}}),
        json!({"method":"error","params":{"threadId":"thread","turnId":"turn","willRetry":false,
            "error":{"message":"Spend limit","codexErrorInfo":"gatewaySpendLimitExceeded"}}}),
        json!({"id":3,"method":"item/commandExecution/requestApproval","params":{}}),
        json!({"method":"model/verification","params":{"threadId":"thread","turnId":"prior","verifications":[]}}),
    ] {
        let mut server = replay(&[notice.clone(), unexpected, done.clone()]);
        assert!(server
            .request_in_scope(request.clone(), scope)
            .await
            .is_err());
        assert_eq!(serde_json::from_slice::<Value>(&server.input)?, request);
    }
    Ok(())
}

#[test]
fn astra_effort_shares_only_the_role_qualification() -> Result<()> {
    use crate::domain::{CapabilityIdentity, RoleKind};
    use crate::provider_compatibility::{AuthorityBinding, BundleSet};
    use crate::providers::{capability_identity_key, CODEX_TRIP_BRIDGE};
    let base = std::env::current_dir()?;
    let scope = SingleAgentReadScope {
        worktree: base.clone(),
        denied_roots: vec![base.join("private")],
        write_denials: vec![],
        executable_read: None,
    };
    let role = RoleKind::Manager;
    let version = super::super::CATALOG_BRIDGE_VERSION;
    let binding = BundleSet::embedded().resolve(Provider::Codex, version, role)?;
    let build = |effort: &str| -> Result<CapabilityIdentity> {
        let server = arguments(
            &scope,
            &base.join("role.sock"),
            &Default::default(),
            Channel::Worker(role),
            effort,
        )?;
        let mut argv = [
            CODEX_TRIP_BRIDGE,
            "--",
            "fingerprint",
            "",
            "manager",
            "service",
            "[]",
        ]
        .map(String::from)
        .to_vec();
        if effort != "high" {
            argv.push(format!("--effort={effort}"));
        }
        let mut launch = argv.clone();
        launch.push("prompt".into());
        assert!(trip::valid_bridge_argv(&launch));
        launch.push("extra".into());
        assert!(!trip::valid_bridge_argv(&launch));
        Ok(CapabilityIdentity {
            provider: Provider::Codex,
            executable: providers::executable_fingerprint(Path::new("/bin/echo"))?,
            executable_version: version.into(),
            role,
            model: MODEL.into(),
            effort: effort.into(),
            permission_policy: "read-only".into(),
            security_policy: json!({"qualification_contract":"functional-v2","transport":TRIP_TRANSPORT,
                "account_hash":"account","server_arguments":server}),
            effective_argv: argv,
            environment_contract: vec![],
            hook_revision: TRIP_TRANSPORT.into(),
            capability_status: None,
            compatibility: Some(AuthorityBinding::from(&binding)),
        })
    };
    let high = build("high")?;
    let medium = build("medium")?;
    let key = capability_identity_key(&high)?;
    assert_eq!(key, providers::supervised_key(&high)?);
    assert_eq!(key, capability_identity_key(&medium)?);
    assert_eq!(
        json!(providers::at_role_effort(&high, "medium")),
        json!(medium)
    );
    assert_ne!(providers::supervised_key(&medium)?, key);
    let ultra = build("ultra")?;
    assert_ne!(capability_identity_key(&ultra)?, key);
    assert!(providers::at_role_effort(&high, "ultra").is_none());
    assert!(providers::at_role_effort(&ultra, "high").is_none());
    assert!(providers::at_role_effort(&ultra, "medium").is_none());
    for mut changed in [medium.clone(), high.clone()] {
        changed.security_policy["account_hash"] = "other".into();
        assert_ne!(capability_identity_key(&changed)?, key);
    }
    let mut changed = medium.clone();
    changed.security_policy["server_arguments"] = high.security_policy["server_arguments"].clone();
    assert!(providers::at_role_effort(&changed, "high").is_none());
    changed = medium.clone();
    changed.effective_argv.pop();
    assert!(providers::at_role_effort(&changed, "high").is_none());
    changed = medium;
    changed.model = "astra-alias".into();
    assert!(providers::at_role_effort(&changed, "high").is_none());
    Ok(())
}

#[test]
fn ultra_needs_an_exact_installed_astra_trip_profile() -> Result<()> {
    let profile = super::super::CATALOG_BRIDGE_VERSION;
    let eligible = |version, profile, model| {
        providers::require_installed_trip_selection(
            Provider::Codex,
            version,
            profile,
            model,
            "ultra",
        )
    };
    eligible(ULTRA_VERSION, profile, MODEL)?;
    assert!(eligible(profile, profile, MODEL).is_err());
    assert!(eligible("codex-cli 0.180.1", profile, MODEL).is_err());
    assert!(eligible(ULTRA_VERSION, profile, "astra-alias").is_err());
    assert!(eligible(ULTRA_VERSION, "unknown", MODEL).is_err());
    assert!(providers::require_installed_writer_selection(
        Provider::Codex,
        ULTRA_VERSION,
        profile,
        MODEL,
        "ultra"
    )
    .is_err());
    Ok(())
}

#[test]
fn thread_keeps_its_effort_on_launch_and_resume() -> Result<()> {
    let cwd = std::env::current_dir()?;
    let id = uuid::Uuid::new_v4().to_string();
    for channel in [
        Channel::Writer,
        Channel::Worker(crate::domain::RoleKind::Implementer),
    ] {
        for resume in [None, Some(id.as_str())] {
            let mut thread = writer_thread(&cwd, &id);
            assert!(validate_thread(&thread, &cwd, resume, false, channel, "medium").is_err());
            thread["reasoningEffort"] = "medium".into();
            validate_thread(&thread, &cwd, resume, false, channel, "medium")?;
            assert!(validate_thread(&thread, &cwd, resume, false, channel, "high").is_err());
            assert!(validate_thread(&thread, &cwd, resume, false, channel, "ultra").is_err());
            thread["reasoningEffort"] = "ultra".into();
            let check = validate_thread(&thread, &cwd, resume, false, channel, "ultra");
            if channel == Channel::Writer {
                assert!(check.is_err());
            } else {
                check?;
            }
        }
    }
    let args = ["--config", r#"model_reasoning_effort="medium""#].map(String::from);
    assert_eq!(argument_effort(&args)?, "medium");
    let ultra = ["--config", r#"model_reasoning_effort="ultra""#].map(String::from);
    assert_eq!(argument_effort(&ultra)?, "ultra");
    assert!(argument_effort(&[args, ultra].concat()).is_err());
    Ok(())
}

#[test]
fn writer_rejects_drift_on_resume() {
    let cwd = std::env::current_dir().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let valid = writer_thread(&cwd, &id);
    validate_thread(&valid, &cwd, Some(&id), false, Channel::Writer, "high").unwrap();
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
        let error =
            validate_thread(&changed, &cwd, Some(&id), false, Channel::Writer, "high").unwrap_err();
        assert_eq!(
            error.is::<CodexPolicyMismatch>(),
            matches!(
                pointer,
                "/model" | "/approvalPolicy" | "/sandbox/writableRoots"
            ),
            "{pointer}: {error}"
        );
    }
}

#[tokio::test]
async fn correlated_codex_policy_failure_invalidates_only_the_reserved_proof() -> Result<()> {
    use crate::domain::{RoleKind, RolePeerProvenance};
    use crate::store::{bind_codex_proof, Store};
    use rusqlite::params;

    let id = uuid::Uuid::new_v4().to_string();
    let cwd = PathBuf::from(format!("/instance/artifacts/worktrees/{id}"));
    let channel = Channel::Worker(RoleKind::Implementer);
    let mut response = writer_thread(&cwd, &id);
    response["approvalPolicy"] = "on-request".into();
    for (request, field) in [
        ("foreign", "/model"),
        ("thread", "/sandbox/networkAccess"),
        ("thread", "/thread/id"),
        ("thread", "/model"),
    ] {
        let mut incomplete = response.clone();
        if request == "thread" {
            *incomplete.pointer_mut(field).unwrap() = Value::Null;
        }
        let error = replay(&[json!({"id":request,"result":incomplete})])
            .open_thread(Some(&id), &cwd, false, channel, "high")
            .await
            .unwrap_err();
        assert!(!error.is::<CodexPolicyMismatch>());
    }
    let mismatch = replay(&[json!({"id":"thread","result":response})])
        .open_thread(Some(&id), &cwd, false, channel, "high")
        .await
        .unwrap_err()
        .downcast::<CodexPolicyMismatch>()?;
    assert!(matches!(mismatch, CodexPolicyMismatch::Approval));

    let store = Store::open(Path::new(":memory:"))?.with_synthetic_compatibility_for_tests("", "");
    let version = "codex-cli 0.177.4";
    let launch = json!({"provider":"codex","role":"implementer","model":MODEL,"effort":"high",
        "executable_version":version,"cwd":cwd,"argv":[providers::CODEX_TRIP_BRIDGE],
        "security_policy":{"transport":TRIP_TRANSPORT,"instance_root":"/instance"}});
    let marker = "Mon Dec  7 12:00:00 2026";
    let process = json!({"pid":45,"process_group_id":44,"native_start_marker":marker,
        "observed_started_at":"2026-12-07T12:00:00Z"});
    let mut peer = RolePeerProvenance {
        peer_pid: 46,
        peer_process_group_id: 44,
        peer_start_marker: marker.into(),
        managed_root_pid: 45,
        managed_root_start_marker: marker.into(),
        state: "managed_process_group_untrusted_payload".into(),
    };
    {
        let db = store.lock()?;
        db.execute_batch(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
               VALUES('p','Project','/project','repo','base','now','now');
             INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
               VALUES('t','p','Task','in_progress','now','now');
             INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
               VALUES('a','t','context','implementation','base',1,'running','now','now');
             INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
               VALUES('g','a','implementer','codex',1,1,'running','authority','now','now');",
        )?;
        db.execute("INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
            VALUES('credential','g',?1,'[]','now')", [crate::auth::hash_secret("fixture")])?;
        db.execute("INSERT INTO sessions(id,role_generation_id,provider,status,launch_state,launch_config_json,
            executable_version,transcript_epoch,process_identity_json,capability_key,created_at,updated_at)
            VALUES('s','g','codex','running','started',?1,?2,'epoch',?3,'original','now','now')",
            params![launch.to_string(),version,process.to_string()])?;
        for key in ["original", "sibling"] {
            db.execute("INSERT INTO capabilities(id,provider,executable_version,role,mode,config_hash,status,checked_at,proof_json)
                VALUES(?1,'codex',?2,'implementer','interactive_pty',?1,'supported','initial',?3)",
                params![key, version, json!({"session_id":"qualification","config_hash":key}).to_string()])?;
        }
        bind_codex_proof(&db, "s", "now")?;
    }
    let context = store.role_context("fixture")?;
    assert!(store
        .record_codex_policy_mismatch(&context, &peer, mismatch)
        .is_err());
    peer.peer_pid = 45;
    store.record_codex_policy_mismatch(&context, &peer, mismatch)?;
    assert!(store
        .record_codex_policy_mismatch(&context, &peer, mismatch)
        .is_err());
    let db = store.lock()?;
    let status = |key: &str| {
        db.query_row(
            "SELECT status FROM capabilities WHERE id=?1",
            [key],
            |row| row.get::<_, String>(0),
        )
    };
    assert_eq!(status("original")?, "unsupported");
    assert_eq!(status("sibling")?, "supported");
    db.execute(
        "UPDATE capabilities SET checked_at='renewed',status='supported' WHERE id='original'",
        [],
    )?;
    drop(db);
    assert!(store
        .record_codex_policy_mismatch(&context, &peer, mismatch)
        .is_err());
    assert_eq!(
        store.lock()?.query_row(
            "SELECT count(*) FROM capabilities WHERE status='supported'",
            [],
            |row| row.get::<_, i64>(0),
        )?,
        2
    );
    Ok(())
}

#[tokio::test]
async fn correlated_codex_writer_mismatch_requires_the_reserved_bridge_and_proof() -> Result<()> {
    use crate::domain::{ExecutionContext, RolePeerProvenance};
    use crate::store::{bind_codex_proof, interruption_tests::seed_single_agent_turn, Store};
    use crate::trip::first_use;
    use rusqlite::params;

    let id = uuid::Uuid::new_v4().to_string();
    let cwd = PathBuf::from(format!("/instance/artifacts/worktrees/{id}"));
    let mut response = writer_thread(&cwd, &id);
    response["model"] = "different".into();
    let mismatch = replay(&[json!({"id":"thread","result":response})])
        .open_thread(Some(&id), &cwd, false, Channel::Writer, "high")
        .await
        .unwrap_err()
        .downcast::<CodexPolicyMismatch>()?;
    assert!(matches!(mismatch, CodexPolicyMismatch::Model));

    let store = Store::open(Path::new(":memory:"))?.with_synthetic_compatibility_for_tests("", "");
    seed_single_agent_turn(&store);
    let policy =
        crate::provider_compatibility::ExecutionPolicy::single_agent_writer(Provider::Codex)
            .content_hash();
    let version = ORIGINAL_BRIDGE_VERSION;
    let launch = json!({"provider":"codex","actor":"single_agent","model":MODEL,"effort":"high",
        "executable_version":version,"argv":[providers::CODEX_WRITER_BRIDGE],"execution_policy_hash":policy,
        "policy_binding":{"effective_hash":"policy"}});
    let native = json!({"provider":"codex","executable_version":version,"executable":{"sha256":"a".repeat(64)},
        "security_policy":{"transport":TRANSPORT,"credential":"bridge_only","model":MODEL,"effort":"high"},
        "hook_revision":TRANSPORT,"policy_binding_hash":"policy"});
    let proof =
        json!({"native_identity":native,"admission_id":"admission","prepared_scope_hash":"scope"})
            .to_string();
    {
        let db = store.lock()?;
        let (definition, hash) = crate::workflow::ensure_single_agent_definition(&db, "now")?;
        db.execute("UPDATE workflow_run_bindings SET definition_state='available',definition_id=?1,definition_hash=?2",
            params![definition,hash])?;
        db.execute("UPDATE workflow_run_profiles SET policy_hash=?1", [&policy])?;
        db.execute("UPDATE execution_bindings SET policy_hash=?1", [&policy])?;
        db.execute(
            "UPDATE agent_profile_revisions SET model=?1,effort='high',policy_hash=?2",
            params![MODEL, policy],
        )?;
        db.execute(
            "UPDATE profile_admissions SET state='activated',activated_at='now',proof_hash=?2,
            capability_key='writer',policy_hash=?1",
            params![policy, crate::store::json_hash(&proof)?],
        )?;
        db.execute("INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
            VALUES('credential','g',?1,'[]','now')", [crate::auth::hash_secret("fixture")])?;
        db.execute("UPDATE sessions SET launch_state='started',launch_config_json=?1,capability_identity_json=?2,
            executable_version=?3,capability_key='writer'",params![launch.to_string(),native.to_string(),version])?;
        let scope = first_use::Scope {
            project: "p",
            task: None,
            setup: None,
            configuration: None,
            execution: Some("config"),
            configuration_hash: "config-hash",
            profile: "profile-hash",
            adapter: "adapter-hash",
            revision: None,
        };
        for key in ["writer", "sibling"] {
            first_use::record(&db, &scope, "single_agent", key, &native, "initial")?;
            db.execute("INSERT INTO capabilities(id,provider,executable_version,role,mode,config_hash,status,checked_at,proof_json)
                VALUES(?1,'codex',?2,'single_agent','single_agent_writer',?1,'supported','initial',?3)",
                params![key,version,proof])?;
        }
        bind_codex_proof(&db, "s", "now")?;
    }
    let ExecutionContext::SingleAgent(context) = store.execution_context("fixture")? else {
        bail!("Expected the writer credential")
    };
    let mut peer = RolePeerProvenance {
        peer_pid: 4243,
        peer_process_group_id: 4242,
        peer_start_marker: "first".into(),
        managed_root_pid: 4242,
        managed_root_start_marker: "first".into(),
        state: "managed_process_group_untrusted_payload".into(),
    };
    assert!(store
        .record_codex_writer_mismatch(&context, &peer, mismatch)
        .is_err());
    peer.peer_pid = 4242;
    store.lock()?.execute(
        "UPDATE capabilities SET checked_at='new' WHERE id='writer'",
        [],
    )?;
    assert!(store
        .record_codex_writer_mismatch(&context, &peer, mismatch)
        .is_err());
    store.lock()?.execute(
        "UPDATE capabilities SET checked_at='initial' WHERE id='writer'",
        [],
    )?;
    store.record_codex_writer_mismatch(&context, &peer, mismatch)?;
    let db = store.lock()?;
    let status = |key| {
        db.query_row(
            "SELECT status FROM capabilities WHERE id=?1",
            [key],
            |row| row.get::<_, String>(0),
        )
    };
    assert_eq!(status("writer")?, "unsupported");
    assert_eq!(status("sibling")?, "supported");
    let remaining: String = db.query_row(
        "SELECT group_concat(capability_key) FROM first_use_bindings WHERE invalidated_at IS NULL",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(remaining, "sibling");
    assert_eq!(
        db.query_row("SELECT state FROM profile_admissions", [], |r| r
            .get::<_, String>(0))?,
        "invalidated"
    );
    Ok(())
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

#[tokio::test]
async fn worker_page_timeout_preserves_the_turn_only_for_a_local_deadline() -> Result<()> {
    let expired = timeout(Duration::ZERO, std::future::pending::<()>())
        .await
        .context("AgentPane did not confirm the role operation")
        .unwrap_err();
    let message = failed_worker_page(expired)?;
    assert_eq!(message["success"], false);
    let hint = message["contentItems"][0]["text"].as_str().unwrap();
    assert!(hint.contains("timed out") && hint.contains("context_index"));
    let remote =
        anyhow::anyhow!("AgentPane did not confirm the role operation: deadline has elapsed");
    assert!(failed_worker_page(remote).is_err());
    Ok(())
}

#[tokio::test]
async fn manager_returns_reference_page_as_dynamic_tool_text() -> Result<()> {
    use crate::providers::agy_role_tools::tests::{
        assert_returned_page, reference_page, reply_with_page,
    };

    // Role::tool requires child pipes even though context_page only uses role IPC.
    let mut child = Command::new("/bin/cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut server = Server {
        input: child.stdin.take().context("Missing stdin pipe")?,
        output: BufReader::new(child.stdout.take().context("Missing stdout pipe")?),
    };
    let role = Role {
        effort: "high",
        channel: Channel::trip(crate::domain::RoleKind::Manager, false, None)?,
        socket: std::env::temp_dir().join(format!("mgr-{}.sock", uuid::Uuid::new_v4().simple())),
        credential: "fixture".into(),
        cwd: PathBuf::from("/fixture"),
        thread: "thread".into(),
    };
    let (cursor, page) = reference_page();
    let old = format!("v1:lessons:0:{}:{}", "a".repeat(32), "b".repeat(32));
    let params = json!({"tool":"context_page","arguments":{"cursor":old}});
    let mut profile_write = None;
    let result = timeout(Duration::from_secs(5), async {
        for error in [
            task_cli::STALE_OR_FOREIGN_PAGE,
            task_cli::STALE_PAGE,
            task_cli::STALE_CONTEXT,
            "role context is unavailable",
        ] {
            let listener = tokio::net::UnixListener::bind(&role.socket)?;
            let reject = async {
                let (mut stream, _) = listener.accept().await?;
                let mut line = String::new();
                BufReader::new(&mut stream).read_line(&mut line).await?;
                let request = RoleRequest::decode_frame(line.as_bytes())?;
                assert_eq!(request.credential, "fixture");
                assert!(matches!(
                    request.operation,
                    RoleOperation::ContextPage { cursor } if cursor == old
                ));
                let response = json!({"ok":false,"result":null,"error":error});
                stream.write_all(format!("{response}\n").as_bytes()).await?;
                Ok::<_, anyhow::Error>(())
            };
            let (response, sent) = tokio::join!(
                role.tool(&mut server, &params, "turn", "call", &mut profile_write),
                reject
            );
            sent?;
            tokio::fs::remove_file(&role.socket).await?;
            if error == "role context is unavailable" {
                assert_eq!(response.unwrap_err().to_string(), error);
                continue;
            }
            let message = response?;
            assert_eq!(message["success"], false);
            let hint = message["contentItems"][0]["text"]
                .as_str()
                .context("Missing hint")?;
            assert!(hint.contains("context_index") && !hint.contains(&old));
        }

        // Fetch a fresh cursor through the same worker, then read the page.
        let listener = tokio::net::UnixListener::bind(&role.socket)?;
        let index = json!({"tool":"context_index","arguments":{}});
        let listing = json!({"v":1,"section":"index","cursor":cursor});
        let (index_result, ()) = tokio::try_join!(
            role.tool(&mut server, &index, "turn", "new-index", &mut profile_write),
            reply_with_page(listener, RoleOperation::ContextIndex, &listing)
        )?;
        assert_eq!(index_result["success"], true);
        let listing: Value = serde_json::from_str(
            index_result["contentItems"][0]["text"]
                .as_str()
                .context("Missing index")?,
        )?;
        tokio::fs::remove_file(&role.socket).await?;
        let listener = tokio::net::UnixListener::bind(&role.socket)?;
        let params = json!({"tool":"context_page","arguments":{"cursor":listing["cursor"]}});
        tokio::try_join!(
            role.tool(&mut server, &params, "turn", "new-page", &mut profile_write),
            reply_with_page(listener, RoleOperation::ContextPage { cursor }, &page)
        )
    })
    .await;
    drop(server);
    child.wait().await?;
    if role.socket.exists() {
        tokio::fs::remove_file(&role.socket).await?;
    }
    let (returned, ()) = result??;
    assert_eq!(returned["success"], true);
    assert_eq!(returned["contentItems"][0]["type"], "inputText");
    assert_returned_page(&returned["contentItems"][0]["text"], &page)
}

#[test]
fn trip_channels_separate_worker_permissions_and_recall() -> Result<()> {
    use crate::domain::RoleKind::*;
    let id = uuid::Uuid::new_v4().to_string();
    for role in [
        Manager,
        Explorer,
        PlanReviewer,
        Implementer,
        CodeReviewer,
        FinalReviewer,
    ] {
        let worker = Channel::trip(role, false, None)?;
        assert_eq!(worker.actor(), role.to_string());
        assert_eq!(
            worker
                .prompt(Path::new("/fixture"), "task")?
                .contains("Do not poll or call another tool"),
            role == Manager
        );
        assert_eq!(worker.writable(), role == Implementer);
        assert_eq!(worker.reviewable(), role == Implementer);
        let setup = Channel::Setup(role, trip::Phase::First);
        assert!(!setup.reviewable());
        assert!(setup.operation("report", &json!({})).is_err());
        assert_eq!(
            setup
                .operation("setup_read", &json!({"relative_path":"README.md"}))
                .is_ok(),
            role == Manager
        );
        assert!(worker
            .operation("request_reviewed_command", &json!({"cmd":"pwd"}))
            .is_err());
        let first = Channel::trip(role, true, None)?;
        let prompt = first.prompt(Path::new("/fixture"), "SECRET")?;
        assert!(prompt.contains("text(await tools.context({}))"));
        assert!(prompt.contains("text(await tools.exec_command("));
        assert!(prompt.contains("functional-challenge.txt"));
        let recall = Channel::trip(role, true, Some(&id));
        if role == FinalReviewer {
            assert!(recall.is_err());
            assert_eq!(
                first.steps().unwrap(),
                ["context", "exec_command", "report_functional"]
            );
        } else {
            let recall = recall?;
            assert_eq!(first.inventory()?, recall.inventory()?);
            assert_eq!(recall.steps().unwrap(), ["report_functional"]);
            assert!(recall.operation("context", &json!({})).is_err());
            let prompt = recall.prompt(Path::new("/fixture"), "SECRET")?;
            assert!(!prompt.contains("SECRET"));
            assert!(
                !prompt.contains("tools.context") && !prompt.contains("functional-challenge.txt")
            );
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires the reviewed Codex release on macOS, ephemeral threads only, no model turns"]
async fn installed_trip_preflight() -> Result<()> {
    use crate::domain::RoleKind::*;
    let installed = providers::inspect_installation(Provider::Codex)?;
    let release = reviewed_release(&installed.executable_version)?;
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).canonicalize()?;
    let base = repo.join(".local").join(format!(
        "ct-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    fs::create_dir(&base)?;
    let outcome = timeout(Duration::from_secs(75), async {
        let socket = base.join("role.sock");
        let _listener = UnixListener::bind(&socket)?;
        for (role, probe) in [
            (Manager, false),
            (Implementer, false),
            (Explorer, true),
            (Explorer, false),
            (PlanReviewer, false),
            (CodeReviewer, false),
            (FinalReviewer, false),
        ] {
            let channel = Channel::trip(role, probe, None)?;
            let id = uuid::Uuid::new_v4().to_string();
            let cwd = if probe {
                base.join("artifacts/runtime-probes")
                    .join(&id)
                    .join(role.to_string())
            } else {
                base.join("artifacts/worktrees").join(&id)
            };
            fs::create_dir_all(&cwd)?;
            let spec = trip::RoleLaunch {
                release,
                version: release.version(),
                effort: "high",
                target: &[],
                role,
                service: &base,
                cwd: &cwd,
                socket: &socket,
                executable: &installed.executable.canonical_path,
            };
            ensure!(spec.channel(None)? == channel);
            let host = std::env::current_exe()?;
            let launch = spec.prepare(
                &host,
                None,
                "task",
                "test-credential",
                "generation",
                "session",
            )?;
            ensure!(launch.executable == host && launch.request_prompt_hash("task").is_ok());
            ensure!(launch.request_prompt_hash("different").is_err());
            ensure!(!serde_json::to_string(&launch.config)?.contains("test-credential"));
            ensure!(providers::capability_key(&launch.config).is_err());
            let mut identity = providers::capability_identity(&launch.config)?;
            trip::require_current(&identity, &cwd)?;
            if role != FinalReviewer {
                let resumed = spec.prepare(
                    &host,
                    Some(&id),
                    "recall",
                    "rotated",
                    "generation",
                    "session",
                )?;
                let recalled = providers::capability_identity(&resumed.config)?;
                ensure!(json!(identity) == json!(recalled));
            }
            identity.security_policy["approval"] = "on-request".into();
            ensure!(trip::require_current(&identity, &cwd).is_err());
            let (args, _) = trip::trip_policy(
                release,
                channel,
                &base,
                &cwd,
                &socket,
                std::slice::from_ref(&repo),
                &[],
                "high",
            )?;
            let mut child =
                child_command(&installed.executable.canonical_path, &cwd, &args).spawn()?;
            let mut server = Server {
                input: child.stdin.take().context("Codex stdin")?,
                output: BufReader::new(child.stdout.take().context("Codex stdout")?),
            };
            server
                .start(release.version(), None, &cwd, true, channel)
                .await?;
            drop(server);
            ensure!(child.wait().await?.success(), "Unexpected preflight exit");
        }
        Ok::<_, anyhow::Error>(())
    })
    .await;
    fs::remove_dir_all(&base)?;
    outcome?
}

#[test]
fn setup_write_requires_the_reserved_implementer_nonce_and_path() -> Result<()> {
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let file = format!("trip-probe-{nonce}.txt");
    let value = json!({"setup_contract":{"nonce":nonce,"role":"implementer","purpose":"profile_probe","workspace_probe_relative_path":file}});
    assert_eq!(
        trip::profile_write_command(&value)?,
        format!("/usr/bin/printf %s {nonce} > {file}")
    );
    for (field, wrong) in [
        ("nonce", "x; exit"),
        ("role", "manager"),
        ("purpose", "runtime_probe"),
        ("workspace_probe_relative_path", "../file"),
    ] {
        let mut bad = value.clone();
        bad["setup_contract"][field] = wrong.into();
        assert!(trip::profile_write_command(&bad).is_err());
    }
    Ok(())
}
