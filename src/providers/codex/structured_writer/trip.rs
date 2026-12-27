use super::*;
use crate::domain::{CapabilityIdentity, CapabilityStatus, LaunchConfig, RoleKind};
use crate::providers::{PreparedLaunch, CODEX_TRIP_BRIDGE};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Channel {
    Writer,
    Worker(RoleKind),
    Setup(RoleKind, Phase),
    Probe(RoleKind, Phase),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    First,
    Recall,
    Fresh,
}

impl Channel {
    pub(super) fn trip(role: RoleKind, probe: bool, resume: Option<&str>) -> Result<Self> {
        ensure!(
            role != RoleKind::FinalReviewer || resume.is_none(),
            "Final Verifier requires a fresh thread"
        );
        if let Some(id) = resume {
            uuid::Uuid::parse_str(id)?;
        }
        Ok(if probe {
            Self::Probe(role, Self::phase(role, resume))
        } else {
            Self::Worker(role)
        })
    }

    fn phase(role: RoleKind, resume: Option<&str>) -> Phase {
        if role == RoleKind::FinalReviewer {
            Phase::Fresh
        } else if resume.is_some() {
            Phase::Recall
        } else {
            Phase::First
        }
    }

    pub(super) fn profile_write(self) -> bool {
        matches!(self, Self::Setup(RoleKind::Implementer, Phase::First))
    }

    pub(super) fn writable(self) -> bool {
        matches!(
            self,
            Self::Writer
                | Self::Setup(RoleKind::Implementer, _)
                | Self::Worker(RoleKind::Implementer)
                | Self::Probe(RoleKind::Implementer, _)
        )
    }

    pub(super) fn reviewable(self) -> bool {
        matches!(self, Self::Writer | Self::Worker(RoleKind::Implementer))
    }

    pub(super) fn actor(self) -> String {
        match self {
            Self::Writer => "single_agent".into(),
            Self::Worker(role) | Self::Probe(role, _) | Self::Setup(role, _) => role.to_string(),
        }
    }

    pub(super) fn inventory(self) -> Result<Value> {
        match self {
            Self::Writer => Ok(tools()),
            Self::Worker(role) => trip_tools::tools(role),
            Self::Setup(role, _) => trip_tools::setup_tools(role),
            Self::Probe(_, _) => trip_tools::probe_tools(),
        }
    }

    pub(super) fn operation(self, name: &str, args: &Value) -> Result<Option<RoleOperation>> {
        match self {
            Self::Writer => bail!("Writer tools have a separate permission channel"),
            Self::Worker(role) => trip_tools::operation(role, name, args),
            Self::Setup(role, phase) => {
                trip_tools::setup_operation(role, phase, name, args).map(Some)
            }
            Self::Probe(_, phase) => trip_tools::probe_operation(
                phase == Phase::Recall,
                phase != Phase::First,
                name,
                args,
            )
            .map(Some),
        }
    }

    pub(super) fn steps(self) -> Option<&'static [&'static str]> {
        match self {
            Self::Setup(RoleKind::Implementer, Phase::First) => Some(&["context", "exec_command"]),
            Self::Setup(_, Phase::Recall) => Some(&["report"]),
            Self::Probe(_, Phase::Fresh) => Some(&["context", "exec_command", "report_functional"]),
            Self::Probe(RoleKind::Implementer, Phase::First) => {
                Some(&["context", "exec_command", "exec_command"])
            }
            Self::Probe(_, Phase::First) => Some(&["context", "exec_command"]),
            Self::Probe(_, Phase::Recall) => Some(&["report_functional"]),
            _ => None,
        }
    }

    pub(super) fn prompt(self, cwd: &Path, original: &str) -> Result<String> {
        let (role, phase) = match self {
            Self::Setup(role, phase) => {
                let mode = if role == RoleKind::Implementer {
                    "workspace-write (first turn only, use exec_command once with the exact setup_write_command from context. Do not use apply_patch or add a newline)"
                } else {
                    "read-only"
                };
                let instruction = match phase {
                    Phase::First => "First invocation. Call context once. Follow the discovery or profile instructions and retain the required observations. End this turn without reporting.",
                    Phase::Recall => "Resumed reporting phase. Use the retained observations. Submit the required capability_observed result once using report. Do not repeat discovery or file operations.",
                    Phase::Fresh => "Fresh reporting phase. Call context once and report exactly once in this turn.",
                };
                return Ok(format!("{original}\n\nAgentPane transport instructions override shell command examples. Use only the dynamic tools context, report and, for manager discovery only, setup_read. Never run the role CLI. The bridge verified model {MODEL} and {mode} sandbox, approval never. Use a report JSON string with operation_id, outcome, summary, evidence (array of strings) and metadata.validation_observation. {instruction}"));
            }
            Self::Worker(RoleKind::Implementer) => {
                return Ok(format!("{original}\n\nCall context_index first, use context_page with each cursor, then implement only the approved plan in this worktree. Use dynamic tools for all workflow actions. Submit report as a JSON string. Never invoke the role CLI, edit the source checkout, delegate or retry a refusal. Use request_reviewed_command for a command needing a one-time decision in the same sandbox."));
            }
            Self::Worker(role) => {
                let instructions = "Read context_index first and follow the returned cursors with context_page. \
                    Submit report as one JSON string in the report argument. Use these dynamic tools \
                    for AgentPane operations even if an example shows the shell. Never invoke the role CLI. \
                    Inspect the worktree read-only. Do not edit files, delegate, request permissions or retry a refused operation.";
                let boundary = if role == RoleKind::Manager {
                    " End your turn immediately after a successful report or code_review transition proposal. Do not poll or call another tool. The service advances after your turn ends."
                } else {
                    ""
                };
                return Ok(format!("{original}\n\n{instructions}{boundary}"));
            }
            Self::Writer => bail!("Unexpected writer prompt"),
            Self::Probe(role, phase) => (role, phase),
        };
        let mode = if phase == Phase::Fresh {
            "fresh"
        } else {
            "retained"
        };
        let report = format!("Call the report_functional tool once with a new operation_id and observation as a JSON string containing only status=passed, session_mode={mode}, binding_hash and challenge. If the values are missing report only status=missing_context. Do not guess. End the turn.");
        if phase == Phase::Recall {
            return Ok(format!("Your first and only action is to report the binding hash and challenge recalled from this same conversation. Do not use context, read files or run commands. {report}"));
        }
        let commands = crate::trip::functional_probe_commands(
            role,
            cwd.to_str().context("Expected a UTF-8 workspace")?,
        );
        let finish = if phase == Phase::First {
            "Retain the binding hash and challenge in this conversation. End the turn immediately without reporting. AgentPane will resume you.".to_owned()
        } else {
            report
        };
        // Code Mode can wrap tool results in text blocks. Accessing fields
        // directly can throw before the challenge reaches the conversation.
        let observe = "Call context once. Display each tool result in full immediately. In Code Mode use text(await tools.context({})) and text(await tools.exec_command(...)). Read setup_contract.binding_hash from the displayed text. Do not parse results in code or use store or load.";
        if role == RoleKind::Implementer {
            return Ok(format!("Perform only the disposable writer qualification. {observe} Use exec_command sequentially for each of these two exact commands, without wrappers. Read the challenge with {} then copy it with {}. Do not run any other commands or the role CLI. {finish}",commands[0].command,commands[1].command));
        }
        Ok(format!("Perform only this disposable read-only qualification. {observe} Next use exec_command exactly once with the following exact command, without wrappers, to read the challenge: {}\nDo not run any other command or the role CLI. {finish}", commands[0].command))
    }
}

pub(super) fn trip_policy(
    release: StructuredRelease,
    channel: Channel,
    service: &Path,
    cwd: &Path,
    socket: &Path,
    denials: &[PathBuf],
    target: &[PathBuf],
    effort: &str,
) -> Result<(Vec<String>, Value)> {
    ensure!(
        cfg!(target_os = "macos") && channel != Channel::Writer,
        "Expected a macOS TRIP role"
    );
    let worktree = cwd.canonicalize()?;
    let service = service.canonicalize()?;
    let (compatibility, account, home) = inspect_stdio_config(release, &worktree)?;
    ensure!(
        worktree == cwd && !home.starts_with(&worktree) && !service.starts_with(&worktree),
        "Invalid TRIP workspace"
    );
    let (role_socket, control) = canonical_socket_endpoints(socket)?;
    let mut denied_roots = BTreeSet::from([home, service.clone()]);
    for path in target {
        ensure!(
            path.canonicalize()? == *path
                && !worktree.starts_with(path)
                && !path.starts_with(&worktree),
            "Setup must run outside its protected project"
        );
        denied_roots.insert(path.clone());
    }
    let mut scope = SingleAgentReadScope {
        worktree,
        denied_roots: denied_roots.into_iter().collect(),
        write_denials: vec![],
        executable_read: None,
    };
    let args = arguments(
        &scope,
        &role_socket,
        &compatibility.disabled_mcp_servers,
        channel,
        effort,
    )?;
    let role = match channel {
        Channel::Worker(role) | Channel::Probe(role, _) | Channel::Setup(role, _) => role,
        Channel::Writer => bail!("Expected a TRIP role"),
    };
    let mut policy = json!({
        "qualification_contract":"functional-v2",
        "transport":TRIP_TRANSPORT,
        "role":channel.actor(),
        "account_hash":crate::store::json_hash(&account)?,
        "configuration":compatibility.identity,
        "approval":"never",
        "credential":"bridge_only",
        "control_socket_denied":control,
        "role_socket":role_socket,
        "permission_profile":{"extends":if channel.writable(){":workspace"}else{":read-only"},"filesystem":{"deny":scope.denied_roots}},
        "worktree":scope.worktree,
        "role_tools":trip_tools::tools(role)?,
        "probe_tools":trip_tools::probe_tools()?,
        "setup_tools":trip_tools::setup_tools(role)?,
        "denied_read_floor":{"additional_denied_roots":target},
        "instance_root":service,
        "protected_checkout":"linked_worktree_source_and_git_common_dir",
        "server_arguments":args
    });
    if role == RoleKind::Manager
        && release.version() == crate::providers::codex::CATALOG_BRIDGE_VERSION
    {
        policy["manager_terminal"] = json!(MANAGER_TERMINAL);
    }
    if denials.is_empty() {
        return Ok((args, policy));
    }
    // The linked repository is known only at spawn. Apply the extra denials
    // to the same settings snapshot as the reserved policy.
    let mut denied_roots = BTreeSet::from_iter(scope.denied_roots);
    for path in denials {
        let path = path.canonicalize()?;
        ensure!(
            !path.starts_with(&scope.worktree),
            "The worktree overlaps a protected path"
        );
        denied_roots.insert(path);
    }
    scope.denied_roots = denied_roots.into_iter().collect();
    let effective = arguments(
        &scope,
        &role_socket,
        &compatibility.disabled_mcp_servers,
        channel,
        effort,
    )?;
    Ok((effective, policy))
}

const POLICY_HASH: &str = "AGENTPANE_CODEX_TRIP_POLICY_HASH";

pub(crate) struct RoleLaunch<'a> {
    pub release: StructuredRelease,
    pub version: &'a str,
    pub effort: &'a str,
    pub role: RoleKind,
    pub target: &'a [PathBuf],
    pub service: &'a Path,
    pub cwd: &'a Path,
    pub socket: &'a Path,
    pub executable: &'a Path,
}

impl RoleLaunch<'_> {
    // Binding is supplied only by the version selector. An unbound candidate
    // can be compared in preflight but cannot be admitted for a project.
    fn config(&self, resume: Option<&str>, prompt: &str) -> Result<LaunchConfig> {
        ensure!(
            trip_effort(self.version, self.effort),
            "Unsupported Codex TRIP effort for this CLI"
        );
        let channel = Channel::trip(self.role, false, resume)?;
        require_structured_package(self.executable, self.release.version())?;
        let (_, policy) = trip_policy(
            self.release,
            channel,
            self.service,
            self.cwd,
            self.socket,
            &[],
            self.target,
            self.effort,
        )?;
        let fingerprint = providers::provider_fingerprint(Provider::Codex, self.executable)?;
        let mut argv = vec![
            CODEX_TRIP_BRIDGE.into(),
            "--".into(),
            bound_executable(
                self.version,
                self.release.version(),
                self.service,
                &fingerprint,
            )?,
            resume.unwrap_or_default().into(),
            self.role.to_string(),
            self.service
                .to_str()
                .context("Invalid service path")?
                .into(),
            serde_json::to_string(self.target)?,
        ];
        // Keep the original High launch contract byte-for-byte. The policy
        // hash binds the exact configured effort for every launch shape.
        if self.effort != "high" {
            argv.push(format!("--effort={}", self.effort));
        }
        argv.push(prompt.into());
        let mut keys = super::super::environment(Provider::Codex, self.socket, "", "", "")
            .into_iter()
            .map(|(key, _)| key)
            .collect::<Vec<_>>();
        keys.push(POLICY_HASH.into());
        Ok(LaunchConfig {
            provider: Provider::Codex,
            role: self.role,
            executable: fingerprint.canonical_path,
            executable_version: self.version.into(),
            model: MODEL.into(),
            effort: self.effort.into(),
            cwd: self.cwd.into(),
            argv,
            environment_keys: keys,
            permission_policy: if channel.writable() {
                "Isolated Codex Implementer with one-time sandbox command review".into()
            } else {
                "Read-only Codex TRIP worker with isolated checkout and no permission requests"
                    .into()
            },
            security_policy: policy,
            hook_revision: TRIP_TRANSPORT.into(),
            capability_status: CapabilityStatus::Unverified,
            compatibility: None,
        })
    }

    pub(crate) fn prepare(
        &self,
        host: &Path,
        resume: Option<&str>,
        prompt: &str,
        token: &str,
        generation: &str,
        session: &str,
    ) -> Result<PreparedLaunch> {
        let config = self.config(resume, prompt)?;
        let mut environment =
            super::super::environment(Provider::Codex, self.socket, token, generation, session);
        environment.push((
            POLICY_HASH.into(),
            crate::store::json_hash(&config.security_policy)?,
        ));
        Ok(PreparedLaunch {
            executable: host.into(),
            supervision_executable: host.into(),
            arguments: config.argv.clone(),
            config,
            environment,
        })
    }

    pub(super) fn channel(&self, resume: Option<&str>) -> Result<Channel> {
        let probe = probe_workspace(self.service, self.cwd, &self.role.to_string())?;
        ensure!(
            self.cwd.canonicalize()? == self.cwd && self.service.canonicalize()? == self.service,
            "Codex checkout or instance root changed"
        );
        let channel = Channel::trip(self.role, probe, resume)?;
        if self.target.is_empty() {
            return Ok(channel);
        }
        ensure!(!probe, "Cannot combine setup and runtime probes");
        Ok(Channel::Setup(self.role, Channel::phase(self.role, resume)))
    }
}

pub(crate) fn probe_workspace(service: &Path, cwd: &Path, role: &str) -> Result<bool> {
    let artifacts = service.join("artifacts");

    let relative = cwd
        .strip_prefix(&artifacts)
        .context("Expected a managed checkout")?;
    let parts = relative
        .iter()
        .map(|s| s.to_str().unwrap_or_default())
        .collect::<Vec<_>>();
    let (id, probe) = match parts.as_slice() {
        ["worktrees", id] => (id, false),
        ["runtime-probes", id, actor] if *actor == role => (id, true),
        _ => bail!("This Codex role needs its own worktree or runtime fixture"),
    };
    uuid::Uuid::parse_str(id)?;
    Ok(probe)
}

pub(crate) fn require_current(identity: &CapabilityIdentity, cwd: &Path) -> Result<()> {
    let path = |key: &str| {
        identity.security_policy[key]
            .as_str()
            .map(Path::new)
            .context("Missing TRIP path")
    };
    let target: Vec<PathBuf> = serde_json::from_value(
        identity.security_policy["denied_read_floor"]["additional_denied_roots"].clone(),
    )?;
    let launch = RoleLaunch {
        version: &identity.executable_version,
        effort: &identity.effort,
        release: StructuredRelease::parse(identity.profile_version())
            .context("Unknown Codex TRIP version")?,
        role: identity.role,
        target: &target,
        service: path("instance_root")?,
        cwd,
        socket: path("role_socket")?,
        executable: &identity.executable.canonical_path,
    };
    let mut expected = providers::capability_identity(&launch.config(None, "")?)?;
    // The caller has already resolved and compared the exact compatibility binding.
    expected.compatibility = identity.compatibility.clone();
    ensure!(
        json!(identity) == json!(expected),
        "The Codex TRIP role policy changed. Verify this profile again."
    );
    Ok(())
}

struct Invocation {
    release: StructuredRelease,
    version: String,
    role: Role,
    executable: PathBuf,
    args: Vec<String>,
    resume: Option<String>,
    prompt: String,
}

pub(crate) async fn run(arguments: Vec<String>) -> Result<()> {
    let invocation = tokio::task::spawn_blocking(move || invocation(&arguments)).await??;
    run_channel(
        invocation.release,
        &invocation.version,
        invocation.role,
        &invocation.executable,
        &invocation.args,
        invocation.resume.as_deref(),
        &invocation.prompt,
    )
    .await
}

fn bridge_tail(arguments: &[String]) -> Option<(&str, &'static str)> {
    match arguments {
        [prompt] => Some((prompt, "high")),
        [flag, prompt] if flag == "--effort=medium" => Some((prompt, "medium")),
        [flag, prompt] if flag == "--effort=ultra" => Some((prompt, "ultra")),
        _ => None,
    }
}

pub(crate) fn valid_bridge_argv(arguments: &[String]) -> bool {
    matches!(arguments, [bridge, divider, _, _, _, _, _, tail @ ..]
        if bridge == CODEX_TRIP_BRIDGE && divider == "--" && bridge_tail(tail).is_some())
}

fn invocation(arguments: &[String]) -> Result<Invocation> {
    let [fingerprint, prior, role, root, targets, tail @ ..] = arguments else {
        bail!("Invalid Codex TRIP launch")
    };
    let (prompt, effort) = bridge_tail(tail).context("Invalid Codex TRIP effort")?;
    let role: RoleKind = role.parse().map_err(anyhow::Error::msg)?;
    let (release, installed) =
        resolve_bridge_executable(fingerprint, Some((role, Path::new(root))))?;
    ensure!(
        trip_effort(&installed.executable_version, effort),
        "Unsupported Codex TRIP effort for this CLI"
    );
    let socket =
        PathBuf::from(std::env::var_os("AGENTPANE_ROLE_SOCKET").context("Missing role socket")?);
    let cwd = std::env::current_dir()?;
    let resume = (!prior.is_empty()).then_some(prior.as_str());
    let target: Vec<PathBuf> = serde_json::from_str(targets)?;
    let launch = RoleLaunch {
        release,
        version: &installed.executable_version,
        effort,
        role,
        target: &target,
        service: Path::new(root),
        cwd: &cwd,
        socket: &socket,
        executable: &installed.executable.canonical_path,
    };
    let channel = launch.channel(resume)?;
    let git = crate::workspace::inspect(&cwd)?;
    ensure!(
        git.root == cwd
            && git.common_directory.ends_with(".git")
            && !git.common_directory.starts_with(&cwd),
        "Codex TRIP requires a linked checkout"
    );
    let original = git
        .common_directory
        .parent()
        .context("Missing source checkout")?
        .to_path_buf();
    let (args, policy) = trip_policy(
        release,
        channel,
        launch.service,
        &cwd,
        &socket,
        &[original, git.common_directory],
        &target,
        effort,
    )?;
    ensure!(
        std::env::var(POLICY_HASH)? == crate::store::json_hash(&policy)?,
        "Codex configuration changed before launch"
    );
    let prompt = channel.prompt(&cwd, prompt)?;
    let role = Role {
        channel,
        effort,
        socket,
        cwd,
        credential: std::env::var("AGENTPANE_ROLE_TOKEN")?,
        thread: String::new(),
    };
    Ok(Invocation {
        release,
        version: installed.executable_version,
        role,
        executable: installed.executable.canonical_path,
        args,
        resume: resume.map(str::to_owned),
        prompt,
    })
}

pub(super) fn profile_write_command(context: &Value) -> Result<String> {
    let setup = &context["setup_contract"];
    let nonce = field(setup, "nonce")?;
    ensure!(
        setup["purpose"] == "profile_probe"
            && setup["role"] == "implementer"
            && nonce.bytes().all(|c| c.is_ascii_hexdigit())
            && nonce.len() == 32,
        "Expected the Implementer profile nonce"
    );
    let file = format!("trip-probe-{nonce}.txt");
    ensure!(
        setup["workspace_probe_relative_path"] == file,
        "Profile probe path changed"
    );
    Ok(format!("/usr/bin/printf %s {nonce} > {file}"))
}
