//! Native Antigravity role qualification on macOS.
use super::{agy, agy_role_tools, ProviderProcess};
use crate::config::atomic_write_mode;
use crate::domain::{ExecutionActor, RoleKind};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

pub(crate) struct RoleSession {
    pub workspace: PathBuf,
    pub native_id: String,
    pub model: String,
    pub marker: String,
    pub prompt: Option<String>,
    pub submitted: bool,
    pub conversation_mismatch: bool,
    pub credential: String,
    pub actor: ExecutionActor,
    pub tools: Vec<String>,
    scope: ToolScope,
    checkout: PathBuf,
    checkout_handle: Option<std::sync::Arc<fs::File>>,
    protected: Vec<PathBuf>,
    pub accepted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolScope {
    Workflow,
    Isolated,
    SetupDiscovery,
    FunctionalFirst,
    FunctionalRecall,
}

impl ToolScope {
    fn names(self, actor: ExecutionActor) -> Result<Vec<String>> {
        Ok(match self {
            Self::Workflow => agy_role_tools::role_tool_names(&actor.key())?,
            Self::Isolated => vec!["context".into(), "report".into()],
            Self::SetupDiscovery => {
                ensure!(
                    actor == ExecutionActor::TripRole(RoleKind::Manager),
                    "Setup discovery requires the reserved Manager"
                );
                vec!["context".into(), "setup_read".into(), "report".into()]
            }
            Self::FunctionalFirst if actor == ExecutionActor::TripRole(RoleKind::FinalReviewer) => {
                vec!["context".into(), "report_functional".into()]
            }
            Self::FunctionalFirst => vec!["context".into()],
            Self::FunctionalRecall => vec!["report_functional".into()],
        })
    }
}

fn can_write(actor: ExecutionActor) -> bool {
    matches!(
        actor,
        ExecutionActor::TripRole(RoleKind::Implementer) | ExecutionActor::SingleAgent
    )
}

fn managed_checkout(root: &Path, checkout: &Path, actor: ExecutionActor) -> bool {
    let artifacts = root.join("artifacts");
    if let Ok(relative) = checkout.strip_prefix(artifacts.join("worktrees")) {
        return relative.components().count() == 1
            && relative
                .to_str()
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok());
    }
    if let Ok(relative) = checkout.strip_prefix(artifacts.join("runtime-probes")) {
        let mut parts = relative.iter();
        return parts
            .next()
            .and_then(|id| id.to_str())
            .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
            && parts.next().and_then(|role| role.to_str()) == Some(actor.key().as_str())
            && parts.next().is_none();
    }
    false
}

impl RoleSession {
    pub(crate) fn directory_scope(
        &self,
    ) -> Result<(std::sync::Arc<fs::File>, PathBuf, Vec<PathBuf>)> {
        ensure!(
            self.scope == ToolScope::Workflow && self.accepted && !self.conversation_mismatch,
            "File discovery requires an accepted ordinary workflow turn"
        );
        Ok((
            self.checkout_handle
                .as_ref()
                .context("Missing AGY checkout handle")?
                .clone(),
            self.checkout.clone(),
            self.protected.clone(),
        ))
    }

    pub(crate) fn matches_inventory(&self, catalog: &[String]) -> bool {
        catalog.len() == self.tools.len() && self.tools.iter().all(|tool| catalog.contains(tool))
    }

    pub(crate) fn allows_tool(&self, call: &Value) -> bool {
        let Some(name) = call["name"].as_str() else {
            return false;
        };
        if let Some(tool) = name.strip_prefix("mcp_agentpane_") {
            return self.tools.iter().any(|allowed| allowed == tool);
        }
        let writing = matches!(
            name,
            "write_file" | "edit_file" | "replace_file_content" | "multi_replace_file_content"
        );
        if !(name == "read_file" || (writing && can_write(self.actor))) {
            return false;
        }
        let Some(args) = call["args"].as_object() else {
            return false;
        };
        let mut paths = args.iter().filter(|(key, _)| {
            matches!(
                key.as_str(),
                "AbsolutePath"
                    | "TargetFile"
                    | "FilePath"
                    | "Path"
                    | "path"
                    | "file_path"
                    | "target_file"
            )
        });
        let Some((_, value)) = paths.next() else {
            return false;
        };
        let Some(path) = value.as_str().map(Path::new) else {
            return false;
        };
        if matches!(
            self.scope,
            ToolScope::FunctionalFirst | ToolScope::FunctionalRecall
        ) {
            let expected = if writing {
                "functional-write.txt"
            } else {
                "functional-challenge.txt"
            };
            if self.scope == ToolScope::FunctionalRecall || path != self.checkout.join(expected) {
                return false;
            }
        }
        if paths.next().is_some() || !path.is_absolute() || !path.starts_with(&self.checkout) {
            return false;
        }
        let target = match fs::symlink_metadata(path) {
            Ok(m) if m.is_file() && m.nlink() == 1 => path.canonicalize().ok(),
            Err(e) if writing && e.kind() == std::io::ErrorKind::NotFound => path
                .parent()
                .and_then(|p| p.canonicalize().ok())
                .zip(path.file_name())
                .map(|(dir, name)| dir.join(name)),
            _ => None,
        };
        target.is_some_and(|p| {
            p == path
                && p.starts_with(&self.checkout)
                && super::agy_directory::visible(&self.checkout, &p, &self.protected)
        })
    }
}

pub(crate) struct ManagedRole {
    pub session: RoleSession,
    pub arguments: Vec<String>,
    pub environment: Vec<(String, String)>,
}

fn path_string(path: &Path) -> Result<&str> {
    let value = path.to_str().context("AGY needs a UTF-8 workspace path")?;
    ensure!(
        path.is_absolute()
            && !value
                .chars()
                .any(|c| c.is_control() || "()*?[]".contains(c)),
        "AGY cannot represent this path in a native permission rule"
    );
    Ok(value)
}

fn directory(path: &Path) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o077 == 0
            && path.canonicalize()? == path,
        "AGY session directory must be private and owned by the service account"
    );
    Ok(())
}

fn quoted(path: &Path) -> Result<String> {
    Ok(serde_json::to_string(path_string(path)?)?)
}

pub(crate) fn require_candidate(id: &crate::domain::CapabilityIdentity) -> Result<()> {
    let tools = agy_role_tools::role_tool_names(&id.role.to_string())?;
    let args = agy::interactive_arguments(id.profile_version(), &id.model, &id.effort, None)?;
    let embedded = id.profile_version() == agy::EMBEDDED_SERVER_VERSION;
    ensure!(
        cfg!(target_os = "macos")
            && agy::supports_interactive(id.profile_version())
            && id.hook_revision == "llmrelay-agy-hook-v1"
            && id.environment_contract == ["TMPDIR"]
            && id.effective_argv == args
            && id.security_policy["language_server"].as_str() == embedded.then_some("embedded")
            && id.security_policy["qualification_contract"] == "functional-v2"
            && id.security_policy["policy_revision"] == "agy-native-role-v2"
            && id.security_policy["native_task_delivery"] == "conversation_bound_pre_invocation"
            && id.security_policy["native_storage"] == "one_reserved_database"
            && id.security_policy["role_tools"] == json!(tools)
            && id.security_policy["setup_target_read_denials"].is_array()
            && id.security_policy["workspace_write"] == (id.role == RoleKind::Implementer),
        "AGY role configuration differs from the native interactive candidate"
    );
    Ok(())
}

// The offline macOS qualification rebuilds the policy of an existing conversation.
#[cfg(all(test, target_os = "macos"))]
pub(super) fn prepare(
    launch: &ProviderProcess<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    root: &Path,
    session_id: &str,
    epoch: &str,
    actor: ExecutionActor,
    scope: ToolScope,
    prompt: String,
    prior_native: Option<&str>,
) -> Result<ManagedRole> {
    let prior = prior_native.context("Policy inspection needs an existing AGY conversation")?;
    prepare_task(
        launch,
        bundles,
        root,
        session_id,
        epoch,
        actor,
        scope,
        prompt,
        Some(prior),
        &[],
        || Ok(()),
    )
}

pub(crate) fn prepare_task(
    launch: &ProviderProcess<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    root: &Path,
    session_id: &str,
    epoch: &str,
    actor: ExecutionActor,
    scope: ToolScope,
    prompt: String,
    prior_native: Option<&str>,
    task_denials: &[PathBuf],
    recheck: impl Fn() -> Result<()>,
) -> Result<ManagedRole> {
    ensure!(
        cfg!(target_os = "macos"),
        "This AGY role policy requires macOS"
    );
    uuid::Uuid::parse_str(session_id)?;
    uuid::Uuid::parse_str(epoch)?;
    let key = match actor {
        ExecutionActor::TripRole(role) => format!("trip:{role}"),
        ExecutionActor::SingleAgent => "writer".into(),
        ExecutionActor::SingleAgentReviewer => {
            anyhow::bail!("AGY does not support a separate reviewer.")
        }
    };
    let profile = bundles
        .profile_version(
            crate::domain::Provider::Agy,
            launch.executable_version,
            &key,
        )
        .context("AGY compatibility has changed. Check the provider and start a new session.")?;
    ensure!(
        agy::supports_interactive(&profile)
            && launch.executable.canonicalize()? == launch.executable
            && super::provider_executable_version(crate::domain::Provider::Agy, launch.executable)?
                == launch.executable_version,
        "AGY changed after role preparation"
    );
    let env = |key: &str| {
        launch
            .environment
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .with_context(|| format!("Missing {key} in reserved role"))
    };
    let model = env("AGENTPANE_AGY_MODEL")?;
    let effort = env("AGENTPANE_AGY_EFFORT")?;
    ensure!(
        launch.arguments == agy::interactive_arguments(&profile, model, effort, prior_native)?,
        "AGY arguments differ from the reserved interactive policy"
    );
    super::require_provider_word("model", model)?;
    ensure!(
        matches!(effort, "low" | "medium" | "high" | "xhigh" | "max"),
        "Unknown AGY effort"
    );
    let home =
        PathBuf::from(std::env::var_os("HOME").context("Missing CLI home")?).canonicalize()?;
    let checkout = launch.cwd.canonicalize()?;
    let helper = launch.supervision_executable.canonicalize()?;
    ensure!(
        !helper.starts_with(&checkout),
        "Install AgentPane outside the test checkout"
    );
    let area = root.join("run/agy");
    recheck()?;
    directory(&area)?;
    let workspace = area.join(session_id);
    directory(&workspace)?;
    ensure!(
        !workspace.starts_with(&checkout)
            && (!checkout.starts_with(root) || managed_checkout(root, &checkout, actor)),
        "Select a disposable checkout outside the AgentPane data directory"
    );
    let config = workspace.join(".agents");
    directory(&config)?;
    let scratch = area.join(format!("{epoch}-scratch"));
    directory(&scratch)?;
    let git = crate::workspace::inspect(&checkout)?;
    let denials = crate::workspace::git_write_denials(&git)?;
    let native_id = match prior_native {
        Some(id) => uuid::Uuid::parse_str(id)?.to_string(),
        None => agy::reserve_conversation(
            launch.executable_version,
            launch.executable,
            &workspace,
            &scratch,
            &denials,
            task_denials,
            &recheck,
        )?,
    };
    if prior_native.is_none() {
        recheck()?;
        directory(&config)?;
    }
    let db = home
        .join(".gemini/antigravity-cli/conversations")
        .join(format!("{native_id}.db"));
    let metadata =
        fs::symlink_metadata(&db).context("AGY did not reserve a local conversation database")?;
    ensure!(
        db.canonicalize()? == db
            && metadata.is_file()
            && metadata.nlink() == 1
            && metadata.uid() == unsafe { libc::geteuid() },
        "Unexpected AGY conversation storage"
    );
    let socket = Path::new(env("AGENTPANE_ROLE_SOCKET")?).canonicalize()?;
    let tools = scope.names(actor)?;
    let mut helper_args = vec![
        "role".to_owned(),
        "mcp".to_owned(),
        "--for-role".to_owned(),
        actor.key(),
    ];
    if scope != ToolScope::Workflow {
        for tool in &tools {
            helper_args.extend(["--tool".to_owned(), tool.clone()]);
        }
    }
    let role_env = json!({"AGENTPANE_ROLE_SOCKET":socket,"AGENTPANE_ROLE_TOKEN": format!("agy-role-{session_id}")});
    let mut helper_env = role_env.clone();
    for (key, value) in super::SUPERVISED_GIT_ENV {
        helper_env[key] = value.into();
    }
    atomic_write_mode(
        &config.join("mcp_config.json"),
        &serde_json::to_vec(&json!({"mcpServers":{
            "agentpane":{"command":helper,"args":helper_args,"env":helper_env}
        }}))?,
        Some(0o600),
    )?;
    // This is a public routing ID. The supervisor resolves the real credential
    // only for the installed helper inside this invocation. The
    // provider and its global hooks receive no role credential in their environment.
    let connection = config.join("role-connection.json");
    atomic_write_mode(&connection, &serde_json::to_vec(&role_env)?, Some(0o600))?;
    let hook = json!({"type":"command","command":format!("{} internal-agy-hook --connection {}",
        super::shell_quote(path_string(&helper)?), super::shell_quote(path_string(&connection)?))});
    let mut hooks = json!({"enabled":true});
    for event in ["SessionStart", "PreInvocation", "PostInvocation", "Stop"] {
        hooks[event] = json!([hook]);
    }
    for event in ["PreToolUse", "PostToolUse"] {
        hooks[event] = json!([{"matcher":".*","hooks":[hook]}]);
    }
    atomic_write_mode(
        &config.join("hooks.json"),
        &serde_json::to_vec(&json!({"agentpane-role":hooks}))?,
        Some(0o600),
    )?;

    let mut allow: Vec<String> = tools
        .iter()
        .map(|tool| format!("mcp(agentpane/{tool})"))
        .collect();
    allow.push(format!("read_file({})", path_string(&checkout)?));
    let mut deny = vec![
        "command(*)".to_owned(),
        "unsandboxed(*)".into(),
        "read_url(*)".into(),
        "execute_url(*)".into(),
    ];
    let mut policy = String::from("(version 1)\n(allow default)\n(deny file-write*)\n");
    policy.push_str(&format!("(allow file-write* (subpath {}) (literal \"/dev/null\") (literal \"/dev/tty\") (regex #\"^/dev/ttys[0-9]+$\"))\n", quoted(&scratch)?));
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let file = PathBuf::from(format!("{}{suffix}", path_string(&db)?));
        if let Ok(metadata) = fs::symlink_metadata(&file) {
            ensure!(
                metadata.is_file() && metadata.nlink() == 1 && file.canonicalize()? == file,
                "Unexpected AGY conversation sidecar"
            );
        }
        policy.push_str(&format!(
            "(allow file-write* (literal {}))\n",
            quoted(&file)?
        ));
    }
    policy.push_str(&format!(
        "(deny file-read-data file-write* (subpath {}))\n",
        quoted(root)?
    ));
    if checkout.starts_with(root) {
        policy.push_str(&format!(
            "(allow file-read-data (subpath {}))\n",
            quoted(&checkout)?
        ));
    }
    if can_write(actor) {
        allow.push(format!("write_file({})", path_string(&checkout)?));
        policy.push_str(&format!(
            "(allow file-write* (subpath {}))\n",
            quoted(&checkout)?
        ));
    } else {
        deny.push("write_file(*)".into());
    }
    let mut protected = vec![
        git.common_directory,
        checkout.join(".git"),
        checkout.join(".agents"),
        checkout.join(".gemini"),
        home.join(".codex"),
        home.join(".claude"),
        home.join(".claude.json"),
        socket.with_file_name("control.sock"),
    ];
    let extra: Vec<PathBuf> = serde_json::from_str(env("AGENTPANE_AGY_DENIALS")?)?;
    protected.extend(extra);
    let mut canonical_protected = Vec::new();
    if !checkout.starts_with(root) {
        canonical_protected.push(root.to_owned());
    }
    let mut denied_paths = std::collections::BTreeSet::new();
    for path in protected {
        if path != root {
            if path.exists() {
                denied_paths.insert(path.canonicalize()?);
            }
            denied_paths.insert(path);
        }
    }
    for path in denied_paths {
        ensure!(
            path != checkout && !checkout.starts_with(&path),
            "AGY checkout overlaps a protected path"
        );
        policy.push_str(&format!(
            "(deny file-read-data file-write* (subpath {}))\n",
            quoted(&path)?
        ));
        deny.push(format!("read_file({})", path_string(&path)?));
        deny.push(format!("write_file({})", path_string(&path)?));
        canonical_protected.push(path);
    }
    // The native runtime needs its configuration and conversation, and the model's
    // file tools must keep the service and its CLI account private.
    deny.push(format!(
        "read_file({})",
        path_string(&home.join(".gemini"))?
    ));
    deny.push(format!(
        "read_file({})",
        path_string(&home.join("Library/Keychains"))?
    ));
    policy.push_str(&format!("(allow file-read-data (subpath {}) (subpath {}) (literal {}) (literal {}))\n(allow file-write* (subpath {}))\n", quoted(&workspace)?, quoted(&scratch)?, quoted(&helper)?, quoted(launch.executable)?, quoted(&scratch)?));
    policy.push_str(&format!(
        "(deny network-outbound (remote unix-socket (path {})))\n",
        quoted(&socket.with_file_name("control.sock"))?
    ));
    let settings = json!({"enableTerminalSandbox":true,"toolPermission":"request-review","permissions":{"allow":allow,"deny":deny}});
    let mut arguments = vec![
        "-p".into(),
        policy,
        path_string(launch.executable)?.into(),
        "--conversation".into(),
        native_id.clone(),
        "--model".into(),
        model.into(),
        "--effort".into(),
        effort.into(),
        "--sandbox".into(),
        "--settings".into(),
        serde_json::to_string(&settings)?,
        "--log-file".into(),
        path_string(&scratch.join("terminal.log"))?.into(),
    ];
    if profile == agy::EMBEDDED_SERVER_VERSION {
        arguments.push("--no-server".into());
    }
    Ok(ManagedRole {
        session: RoleSession {
            workspace,
            native_id,
            model: model.into(),
            marker: format!("AgentPane role {epoch}"),
            prompt: Some(match scope {
                ToolScope::Isolated | ToolScope::SetupDiscovery => format!("{prompt}\n\nIn this AGY session, use the AgentPane context tool for direct role context and the AgentPane report tool for structured role reports. Any authorized setup-read uses setup_read. These tool names replace shell command spellings in the task. Keep all timing, recall, evidence, and approval requirements."),
                ToolScope::Workflow if actor == ExecutionActor::SingleAgent => format!("{prompt}\nTo discover files, call context with directory set to . or a checkout-relative subdirectory. Use next_after as after for more entries."),
                ToolScope::Workflow => format!("{prompt}\n\nUse the AgentPane MCP tools for workflow actions. Read the task with context_index and follow every context_page cursor. Use the role's report and other authorized workflow tools directly. For file discovery, call context_index with directory set to . or a checkout-relative subdirectory. Use next_after as after for more entries. Native file tools take absolute paths in the assigned checkout at {}.",checkout.display()),
                _ => prompt,
            }),
            submitted: false,
            conversation_mismatch: false,
            credential: env("AGENTPANE_ROLE_TOKEN")?.into(),
            actor,
            tools,
            scope,
            checkout_handle: (scope == ToolScope::Workflow).then(|| super::agy_directory::open(&checkout).map(std::sync::Arc::new)).transpose()?,
            checkout,
            protected: canonical_protected,
            accepted: false,
        },
        arguments,
        environment: vec![("TMPDIR".into(), path_string(&scratch)?.into())],
    })
}

pub(crate) async fn run_hook(connection: &Path) -> Result<()> {
    use std::io::{Read, Write};
    let mut bytes = Vec::new();
    std::io::stdin()
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 1024 * 1024,
        "AGY hook payload exceeds the role limit"
    );
    let payload: Value = serde_json::from_slice(&bytes)?;
    let fallback = match payload["hookEventName"].as_str() {
        Some("PreInvocation") => json!({"terminationBehavior":"terminate"}),
        Some("PreToolUse") => {
            json!({"decision":"deny","reason":"AgentPane could not verify the active role"})
        }
        _ => json!({}),
    };
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(6),
        relay_hook(connection, payload),
    )
    .await;
    let response = match result {
        Ok(Ok(value)) => value,
        _ => fallback,
    };
    writeln!(std::io::stdout(), "{response}")?;
    Ok(())
}

async fn relay_hook(connection: &Path, payload: Value) -> Result<Value> {
    let env: Value = serde_json::from_slice(&fs::read(connection)?)?;
    let request = crate::task_cli::RoleRequest {
        credential: env["AGENTPANE_ROLE_TOKEN"]
            .as_str()
            .context("Missing role credential")?
            .into(),
        operation: crate::task_cli::RoleOperation::AgyHook { payload },
    };
    let socket = Path::new(
        env["AGENTPANE_ROLE_SOCKET"]
            .as_str()
            .context("Missing role socket")?,
    );
    Ok(crate::task_cli::request(socket, &request).await?.result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_checkout_accepts_only_the_owned_worktree_or_role_fixture() {
        let data = Path::new("/service");
        let id = uuid::Uuid::new_v4().to_string();
        let actor = ExecutionActor::TripRole(RoleKind::PlanReviewer);
        let tree = data.join("artifacts/worktrees").join(&id);
        assert!(managed_checkout(data, &tree, actor));
        assert!(!managed_checkout(data, &tree.join("child"), actor));
        let fixture = data.join("artifacts/runtime-probes").join(id);
        assert!(managed_checkout(
            data,
            &fixture.join("plan_reviewer"),
            actor
        ));
        assert!(!managed_checkout(data, &fixture.join("implementer"), actor));
        assert!(!managed_checkout(data, &data.join("state"), actor));
    }

    #[test]
    fn scoped_helper_and_file_tools_follow_the_reserved_turn() -> Result<()> {
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&root)?;
        let actor = ExecutionActor::TripRole(RoleKind::Implementer);
        let scope = ToolScope::FunctionalFirst;
        let mut turn = RoleSession {
            workspace: root.clone(),
            native_id: String::new(),
            model: String::new(),
            marker: String::new(),
            prompt: None,
            submitted: false,
            conversation_mismatch: false,
            credential: String::new(),
            actor,
            tools: scope.names(actor)?,
            scope,
            checkout: root.clone(),
            checkout_handle: None,
            protected: vec![root.join(".git")],
            accepted: false,
        };
        assert!(turn.matches_inventory(&["context".into()]));
        assert!(!turn.matches_inventory(&["report_functional".into(), "context".into()]));
        assert_eq!(
            ToolScope::FunctionalFirst.names(ExecutionActor::TripRole(RoleKind::FinalReviewer))?,
            ["context", "report_functional"]
        );
        assert!(!turn.matches_inventory(&["context".into(), "context".into()]));
        assert!(!turn.matches_inventory(&["report".into()]));
        let read = root.join("functional-challenge.txt");
        fs::write(&read, "challenge")?;
        let read_call = json!({"name":"read_file","args":{"path":read}});
        let write_call =
            json!({"name":"write_file","args":{"path":root.join("functional-write.txt")}});
        assert!(turn.allows_tool(&read_call) && turn.allows_tool(&write_call));
        assert!(
            !turn.allows_tool(&json!({"name":"write_file","args":{"path":root.join("unrelated")}}))
        );
        turn.scope = ToolScope::FunctionalRecall;
        turn.tools = turn.scope.names(actor)?;
        assert!(!turn.allows_tool(&read_call) && !turn.allows_tool(&write_call));
        assert!(!turn.allows_tool(&json!({"name":"mcp_agentpane_context"})));
        assert!(turn.allows_tool(&json!({"name":"mcp_agentpane_report_functional"})));
        assert_eq!(ToolScope::Isolated.names(actor)?, ["context", "report"]);
        fs::remove_file(read)?;
        fs::remove_dir(root)?;
        Ok(())
    }
}
