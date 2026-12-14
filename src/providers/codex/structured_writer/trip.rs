use super::*;
use crate::domain::{CapabilityIdentity, CapabilityStatus, LaunchConfig, RoleKind};
use crate::providers::{PreparedLaunch, CODEX_TRIP_BRIDGE};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Channel {
    Writer,
    Worker(RoleKind),
    Probe(RoleKind, Phase),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    First,
    Recall,
    Fresh,
}

impl Channel {
    pub(super) fn reader(role: RoleKind, probe: bool, resume: Option<&str>) -> Result<Self> {
        ensure!(
            matches!(
                role,
                RoleKind::Explorer
                    | RoleKind::PlanReviewer
                    | RoleKind::CodeReviewer
                    | RoleKind::FinalReviewer
            ),
            "This structured channel accepts only read-only TRIP workers"
        );
        ensure!(
            role != RoleKind::FinalReviewer || resume.is_none(),
            "Final Verifier requires a fresh thread"
        );
        if let Some(id) = resume {
            uuid::Uuid::parse_str(id)?;
        }
        if !probe {
            return Ok(Self::Worker(role));
        }
        let phase = if role == RoleKind::FinalReviewer {
            Phase::Fresh
        } else if resume.is_some() {
            Phase::Recall
        } else {
            Phase::First
        };
        Ok(Self::Probe(role, phase))
    }

    pub(super) fn actor(self) -> String {
        match self {
            Self::Writer => "single_agent".into(),
            Self::Worker(role) | Self::Probe(role, _) => role.to_string(),
        }
    }

    pub(super) fn inventory(self) -> Result<Value> {
        match self {
            Self::Writer => Ok(tools()),
            Self::Worker(role) => trip_tools::tools(role),
            Self::Probe(_, _) => trip_tools::probe_tools(),
        }
    }

    pub(super) fn operation(self, name: &str, args: &Value) -> Result<RoleOperation> {
        match self {
            Self::Writer => bail!("Writer tools have a separate permission channel"),
            Self::Worker(role) => trip_tools::operation(role, name, args),
            Self::Probe(_, phase) => trip_tools::probe_operation(
                phase == Phase::Recall,
                phase != Phase::First,
                name,
                args,
            ),
        }
    }

    pub(super) fn steps(self) -> Option<&'static [&'static str]> {
        match self {
            Self::Probe(_, Phase::Fresh) => Some(&["context", "exec_command", "report_functional"]),
            Self::Probe(_, Phase::First) => Some(&["context", "exec_command"]),
            Self::Probe(_, Phase::Recall) => Some(&["report_functional"]),
            _ => None,
        }
    }

    pub(super) fn prompt(self, cwd: &Path, original: &str) -> Result<String> {
        let (role, phase) = match self {
            Self::Worker(_) => {
                let instructions = "Read context_index first and follow the returned cursors with context_page. \
                    Submit report as one JSON string in the report argument. Use these dynamic tools \
                    for LLMRelay operations even if an example shows the shell. Never invoke the role CLI. \
                    Inspect the worktree read-only. Do not edit files, delegate, request permissions or retry a refused operation.";
                return Ok(format!("{original}\n\n{instructions}"));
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
            "Retain the binding hash and challenge in this conversation. End the turn immediately without reporting. LLMRelay will resume you.".to_owned()
        } else {
            report
        };
        Ok(format!("Perform only this disposable read-only qualification. Call the context tool once and retain setup_contract.binding_hash. Next use exec_command exactly once with the following exact command, without wrappers, to read the challenge: {}\nDo not run any other command or the role CLI. {finish}", commands[0].command))
    }
}

pub(super) fn reader_policy(
    channel: Channel,
    service: &Path,
    cwd: &Path,
    socket: &Path,
    denials: &[PathBuf],
) -> Result<(Vec<String>, Value)> {
    ensure!(
        cfg!(target_os = "macos") && channel != Channel::Writer,
        "Expected a macOS TRIP reader"
    );
    let worktree = cwd.canonicalize()?;
    let service = service.canonicalize()?;
    let (compatibility, account, home) = inspect_stdio_config(&worktree)?;
    ensure!(
        worktree == cwd && !home.starts_with(&worktree) && !service.starts_with(&worktree),
        "Invalid reader workspace"
    );
    let (role_socket, control) = canonical_socket_endpoints(socket)?;
    let denied_roots = BTreeSet::from([home, service.clone()]);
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
    )?;
    let role = match channel {
        Channel::Worker(role) | Channel::Probe(role, _) => role,
        Channel::Writer => bail!("Expected a reader"),
    };
    let policy = json!({
        "qualification_contract":"functional-v2",
        "transport":TRIP_TRANSPORT,
        "role":channel.actor(),
        "account_hash":crate::store::json_hash(&account)?,
        "configuration":compatibility.identity,
        "approval":"never",
        "credential":"bridge_only",
        "control_socket_denied":control,
        "role_socket":role_socket,
        "permission_profile":{"extends":":read-only","filesystem":{"deny":scope.denied_roots}},
        "worktree":scope.worktree,
        "role_tools":trip_tools::tools(role)?,
        "probe_tools":trip_tools::probe_tools()?,
        "instance_root":service,
        "protected_checkout":"linked_worktree_source_and_git_common_dir",
        "server_arguments":args
    });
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
    )?;
    Ok((effective, policy))
}

const POLICY_HASH: &str = "LLMRELAY_CODEX_TRIP_POLICY_HASH";

pub(crate) struct Reader<'a> {
    pub role: RoleKind,
    pub service: &'a Path,
    pub cwd: &'a Path,
    pub socket: &'a Path,
    pub executable: &'a Path,
}

impl Reader<'_> {
    // Binding is supplied only by the version selector. An unbound candidate
    // can be compared in preflight but cannot be admitted for a project.
    fn config(&self, resume: Option<&str>, prompt: &str) -> Result<LaunchConfig> {
        let channel = Channel::reader(self.role, false, resume)?;
        let (_, policy) = reader_policy(channel, self.service, self.cwd, self.socket, &[])?;
        let fingerprint = providers::executable_fingerprint(self.executable)?;
        let argv = vec![
            CODEX_TRIP_BRIDGE.into(),
            "--".into(),
            serde_json::to_string(&fingerprint)?,
            resume.unwrap_or_default().into(),
            self.role.to_string(),
            self.service
                .to_str()
                .context("Invalid service path")?
                .into(),
            prompt.into(),
        ];
        let mut keys = super::super::environment(Provider::Codex, self.socket, "", "", "")
            .into_iter()
            .map(|(key, _)| key)
            .collect::<Vec<_>>();
        keys.push(POLICY_HASH.into());
        Ok(LaunchConfig {
            provider: Provider::Codex,
            role: self.role,
            executable: fingerprint.canonical_path,
            executable_version: VERSION.into(),
            model: MODEL.into(),
            effort: "high".into(),
            cwd: self.cwd.into(),
            argv,
            environment_keys: keys,
            permission_policy:
                "Read-only Codex TRIP worker with isolated checkout and no permission requests"
                    .into(),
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
        Channel::reader(self.role, probe, resume)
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
            .context("Missing reader path")
    };
    let reader = Reader {
        role: identity.role,
        service: path("instance_root")?,
        cwd,
        socket: path("role_socket")?,
        executable: &identity.executable.canonical_path,
    };
    let mut expected = providers::capability_identity(&reader.config(None, "")?)?;
    // The caller has already resolved and compared the exact compatibility binding.
    expected.compatibility = identity.compatibility.clone();
    ensure!(
        json!(identity) == json!(expected),
        "The Codex TRIP reader policy changed. Verify this profile again."
    );
    Ok(())
}

struct Invocation {
    role: Role,
    executable: PathBuf,
    args: Vec<String>,
    resume: Option<String>,
    prompt: String,
}

pub(crate) async fn run(arguments: Vec<String>) -> Result<()> {
    let invocation = tokio::task::spawn_blocking(move || invocation(&arguments)).await??;
    run_channel(
        invocation.role,
        &invocation.executable,
        &invocation.args,
        invocation.resume.as_deref(),
        &invocation.prompt,
    )
    .await
}

fn invocation(arguments: &[String]) -> Result<Invocation> {
    let [fingerprint, prior, role, root, prompt] = arguments else {
        bail!("Invalid Codex TRIP launch")
    };
    let role: RoleKind = role.parse().map_err(anyhow::Error::msg)?;
    crate::provider_compatibility::BundleSet::embedded().resolve(Provider::Codex, VERSION, role)?;
    let installed = providers::inspect_installation(Provider::Codex)?;
    ensure!(
        installed.executable_version == VERSION
            && *fingerprint == serde_json::to_string(&installed.executable)?,
        "Codex changed before startup"
    );
    let socket =
        PathBuf::from(std::env::var_os("AGENTICJIRA_ROLE_SOCKET").context("Missing role socket")?);
    let cwd = std::env::current_dir()?;
    let resume = (!prior.is_empty()).then_some(prior.as_str());
    let reader = Reader {
        role,
        service: Path::new(root),
        cwd: &cwd,
        socket: &socket,
        executable: &installed.executable.canonical_path,
    };
    let channel = reader.channel(resume)?;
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
    let (args, policy) = reader_policy(
        channel,
        reader.service,
        &cwd,
        &socket,
        &[original, git.common_directory],
    )?;
    ensure!(
        std::env::var(POLICY_HASH)? == crate::store::json_hash(&policy)?,
        "Codex configuration changed before launch"
    );
    let prompt = channel.prompt(&cwd, prompt)?;
    let role = Role {
        channel,
        socket,
        cwd,
        credential: std::env::var("AGENTICJIRA_ROLE_TOKEN")?,
        thread: String::new(),
    };
    Ok(Invocation {
        role,
        executable: installed.executable.canonical_path,
        args,
        resume: resume.map(str::to_owned),
        prompt,
    })
}
