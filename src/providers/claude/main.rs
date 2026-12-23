use super::{CapabilityIdentity, PreparedLaunch, Provider, RoleKind};
use crate::domain::{ExecutableFingerprint, HookInvocation, LaunchConfig};
use crate::providers::{self, shell_quote};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

#[cfg(test)]
mod tests;

const REVISION: &str = "claude-main-guard-v1";

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct MainGuard {
    role: RoleKind,
    root: PathBuf,
    device: u64,
    inode: u64,
    helper: ExecutableFingerprint,
    protected: Vec<PathBuf>,
}

impl MainGuard {
    fn new(role: RoleKind, scope: &Value) -> Result<Self> {
        let root: PathBuf = serde_json::from_value(scope["root"].clone())?;
        let helper: ExecutableFingerprint =
            serde_json::from_value(scope["helper_executable"].clone())?;
        let mut protected: Vec<PathBuf> = serde_json::from_value(scope["protected_roots"].clone())?;
        ensure!(
            scope["workspace_mode"] == "main_checkout"
                && root.is_absolute()
                && helper.canonical_path.is_absolute()
                && !helper.canonical_path.starts_with(&root)
                && !protected.is_empty()
                && protected.iter().all(|p| p.is_absolute()
                    && !root.starts_with(p)
                    && !helper.canonical_path.starts_with(p)),
            "Claude needs a separate original folder, helper and protected service directory"
        );
        protected.retain(|path| path.starts_with(&root));
        // A linked checkout has a .git file even when its common directory is elsewhere.
        for relative in [".git", ".local/trip-explorer", ".local/worktree-cleanup"] {
            protected.push(root.join(relative));
        }
        protected.sort();
        protected.dedup();
        Ok(Self {
            role,
            root,
            device: scope["root_identity"]["device"]
                .as_u64()
                .context("Missing checkout device")?,
            inode: scope["root_identity"]["inode"]
                .as_u64()
                .context("Missing checkout inode")?,
            helper,
            protected,
        })
    }

    fn encode(&self) -> Result<String> {
        let encoded = hex::encode(serde_json::to_vec(self)?);
        ensure!(
            encoded.len() <= 64 * 1024,
            "Claude checkout protections exceed the native hook limit"
        );
        Ok(encoded)
    }

    fn current_root(&self, root: &Path) -> bool {
        root == self.root
            && root.canonicalize().is_ok_and(|p| p == root)
            && root
                .metadata()
                .is_ok_and(|m| m.is_dir() && m.dev() == self.device && m.ino() == self.inode)
    }

    fn current_helper(&self) -> bool {
        let helper = &self.helper.canonical_path;
        helper.symlink_metadata().is_ok_and(|m| {
            m.is_file() && m.nlink() == 1 && m.mode() & 0o022 == 0 && m.mode() & 0o111 != 0
        }) && providers::executable_fingerprint(helper).is_ok_and(|f| f == self.helper)
    }

    fn native_denials(&self) -> Vec<String> {
        let mut rules = vec!["Glob".to_owned()];
        for path in &self.protected {
            for tool in ["Read", "Edit", "Write"] {
                rules.push(format!("{tool}(/{})", path.display()));
                rules.push(format!("{tool}(/{}/**)", path.display()));
            }
        }
        rules
    }
}

pub(crate) fn bind_main_guard(launch: &mut PreparedLaunch, scope: &Value) -> Result<()> {
    let config = &mut launch.config;
    ensure!(
        providers::supports_direct_checkout(
            Provider::Claude,
            &config.executable_version,
            config.profile_version(),
            false
        ) && config.security_policy["qualification_contract"] == "functional-v2"
            && config.security_policy["checkout_scope"] == *scope,
        "Claude needs exact original-folder support and a task-specific functional check"
    );
    let guard = MainGuard::new(config.role, scope)?;
    ensure!(
        guard.current_root(&config.cwd)
            && guard.current_helper()
            && launch.supervision_executable == guard.helper.canonical_path,
        "The original folder or AgentPane helper changed during Claude preparation"
    );
    let index = launch
        .arguments
        .iter()
        .position(|arg| arg == "--settings")
        .context("Missing Claude settings")?
        + 1;
    let mut settings: Value = serde_json::from_str(
        launch
            .arguments
            .get(index)
            .context("Missing Claude settings value")?,
    )?;
    let command = settings
        .pointer_mut("/hooks/PreToolUse/0/hooks/0/command")
        .context("Missing Claude tool guard")?;
    *command = format!(
        "{} --main-policy {}",
        command.as_str().context("Missing Claude tool guard")?,
        guard.encode()?
    )
    .into();
    settings["permissions"]["deny"]
        .as_array_mut()
        .context("Missing Claude permission denials")?
        .extend(guard.native_denials().into_iter().map(Value::String));
    if config.role == RoleKind::Implementer {
        let mut writes: Vec<PathBuf> = serde_json::from_value(scope["protected_roots"].clone())?;
        writes.extend(guard.protected);
        writes.sort();
        writes.dedup();
        settings["sandbox"]["filesystem"]["denyWrite"] = serde_json::to_value(&writes)?;
        config.security_policy["native_sandbox"]["filesystem_deny_write"] =
            serde_json::to_value(writes)?;
    }
    config.security_policy["claude_main_guard"] = REVISION.into();
    launch.arguments[index] = serde_json::to_string(&settings)?;
    config.argv = launch.arguments.clone();
    Ok(())
}

pub(super) fn validate_binding<'a>(
    identity: &'a CapabilityIdentity,
    settings: &Value,
) -> Result<(&'a str, String)> {
    let policy = &identity.security_policy;
    let scope = &policy["checkout_scope"];
    let guard = MainGuard::new(identity.role, scope)?;
    let root = scope["root"]
        .as_str()
        .context("Missing Claude original folder")?;
    let native = &policy["native_sandbox"];
    let files = &settings["sandbox"]["filesystem"];
    let reads: Vec<PathBuf> = serde_json::from_value(files["denyRead"].clone())?;
    let writes: Vec<PathBuf> = serde_json::from_value(files["denyWrite"].clone())?;
    let protected: Vec<PathBuf> = serde_json::from_value(scope["protected_roots"].clone())?;
    let denied = settings["permissions"]["deny"]
        .as_array()
        .context("Missing native denials")?;
    let readonly = identity.role != RoleKind::Implementer;
    ensure!(
        providers::supports_direct_checkout(
            Provider::Claude,
            &identity.executable_version,
            identity.profile_version(),
            false
        ) && identity
            .compatibility
            .as_ref()
            .is_some_and(|binding| !binding.synthetic_origin)
            && policy["claude_main_guard"] == REVISION
            && policy["execution_actor"] == identity.role.to_string()
            && policy["qualification_contract"] == "functional-v2"
            && policy.get("runtime_probe_command_policy").is_none()
            && policy.get("main_readonly_command_policy").is_some() == readonly
            && (!readonly
                || policy["main_readonly_command_policy"]["commands"][0]["operation"]
                    == "fixture_read")
            && policy["setup_target_read_denials"] == scope["protected_roots"]
            && native["filesystem_deny_read"] == files["denyRead"]
            && native["filesystem_deny_write"] == files["denyWrite"]
            && protected
                .iter()
                .all(|p| reads.contains(p) && writes.contains(p))
            && (readonly || guard.protected.iter().all(|p| writes.contains(p)))
            && guard
                .native_denials()
                .iter()
                .all(|rule| denied.iter().any(|d| d == rule)),
        "Claude lost the exact original-folder policy, helper or protected paths"
    );
    Ok((
        root,
        format!(
            "'<agentpane-hook>' --event 'PreToolUse' --writer-root {} --main-policy {}",
            shell_quote(root),
            guard.encode()?
        ),
    ))
}

pub(crate) fn main_tool_in_scope(root: &Path, payload: &Value, encoded: &str) -> bool {
    let Some(guard) = hex::decode(encoded)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<MainGuard>(&bytes).ok())
    else {
        return false;
    };
    if !guard.current_root(root) || payload["cwd"].as_str().map(Path::new) != Some(root) {
        return false;
    }
    let input = &payload["tool_input"];
    let Some(fields) = input.as_object() else {
        return false;
    };
    let only = |names: &[&str]| fields.keys().all(|key| names.contains(&key.as_str()));
    let writer = guard.role == RoleKind::Implementer;
    let tool = payload["tool_name"].as_str();
    let file = match tool {
        Some("Read") if only(&["file_path", "offset", "limit", "pages"]) => &input["file_path"],
        Some("Edit")
            if writer && only(&["file_path", "old_string", "new_string", "replace_all"]) =>
        {
            &input["file_path"]
        }
        Some("Write") if writer && only(&["file_path", "content"]) => &input["file_path"],
        Some("Grep")
            if only(&[
                "path",
                "pattern",
                "output_mode",
                "-i",
                "-n",
                "-A",
                "-B",
                "-C",
                "context",
                "head_limit",
                "offset",
                "multiline",
            ]) && input["pattern"]
                .as_str()
                .is_some_and(|pattern| !pattern.starts_with('-')) =>
        {
            &input["path"]
        }
        Some("Bash") => {
            return bash_command(input).is_some_and(|script| guard.command(script, input));
        }
        _ => return false,
    };
    file.as_str()
        .is_some_and(|file| guard.file_allowed(file, tool == Some("Write")))
}

fn bash_command(input: &Value) -> Option<&str> {
    let only_known_fields = input.as_object()?.keys().all(|k| {
        matches!(
            k.as_str(),
            "command"
                | "timeout"
                | "description"
                | "run_in_background"
                | "dangerouslyDisableSandbox"
        )
    });
    if !only_known_fields
        || ["run_in_background", "dangerouslyDisableSandbox"]
            .iter()
            .any(|&k| input.get(k).is_some_and(|v| v != false))
    {
        return None;
    }
    input["command"].as_str()
}

pub(crate) fn is_main_listing(launch: &LaunchConfig, input: &Value) -> bool {
    launch.provider == Provider::Claude
        && launch.security_policy["claude_main_guard"] == REVISION
        && providers::supports_direct_checkout(
            Provider::Claude,
            &launch.executable_version,
            launch.profile_version(),
            false,
        )
        && MainGuard::new(launch.role, &launch.security_policy["checkout_scope"]).is_ok_and(
            |guard| {
                guard.current_root(&launch.cwd)
                    && bash_command(input).is_some_and(|command| guard.listing(command))
            },
        )
}

impl MainGuard {
    fn checked_path(&self, raw: &str) -> Option<PathBuf> {
        if raw.is_empty() || raw.starts_with(['~', '-']) || raw.chars().any(char::is_control) {
            return None;
        }
        let path = self.root.join(raw);
        let relative = path.strip_prefix(&self.root).ok()?;
        let mut local = false;
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return None;
            };
            let name = name.to_str()?.to_ascii_lowercase();
            if matches!(
                name.as_str(),
                ".git" | ".claude" | ".claude.json" | ".codex"
            ) || (local && matches!(name.as_str(), "trip-explorer" | "worktree-cleanup"))
                || name.starts_with(".agentpane-main-")
            {
                return None;
            }
            local = name == ".local";
        }
        if self.protected.iter().any(|p| {
            let Ok(suffix) = p.strip_prefix(&self.root) else {
                return true;
            };
            suffix.components().count() <= relative.components().count()
                && suffix
                    .components()
                    .zip(relative.components())
                    .all(|(left, right)| left.as_os_str().eq_ignore_ascii_case(right.as_os_str()))
        }) {
            return None;
        }
        Some(path)
    }

    fn file_allowed(&self, raw: &str, create: bool) -> bool {
        let Some(path) = self.checked_path(raw) else {
            return false;
        };
        if self.protected.iter().any(|p| p.starts_with(&path)) {
            return false;
        }
        match path.symlink_metadata() {
            Ok(m) => m.is_file() && m.nlink() == 1 && path.canonicalize().is_ok_and(|p| p == path),
            Err(e) if create && e.kind() == std::io::ErrorKind::NotFound => {
                path.parent().is_some_and(|p| {
                    p.is_dir() && p.canonicalize().is_ok_and(|resolved| resolved == p)
                })
            }
            _ => false,
        }
    }

    fn listing(&self, script: &str) -> bool {
        let Ok(args) = crate::permissions::simple_argv(script) else {
            return false;
        };
        let [_, _, _, path] = args.as_slice() else {
            return false;
        };
        script == format!("/bin/ls -1 -- {}", shell_quote(path))
            && self
                .checked_path(path)
                .is_some_and(|dir| dir.is_dir() && dir.canonicalize().is_ok_and(|p| p == dir))
    }

    fn command(&self, script: &str, input: &Value) -> bool {
        if script.starts_with("/bin/cat -- ") {
            return self.probe_command(script);
        }
        if script.starts_with("/bin/ls ") {
            return self.listing(script);
        }
        let helper = &self.helper.canonical_path;
        if script.starts_with(&format!(
            "{} role context | /usr/bin/grep ",
            shell_quote(&helper.to_string_lossy())
        )) {
            return crate::permissions::is_filtered_role_context_command(script, helper)
                && self.current_helper();
        }
        let Ok(args) = crate::permissions::simple_argv(script) else {
            return false;
        };
        let [executable, role, operation, rest @ ..] = args.as_slice() else {
            return false;
        };
        if executable.as_str() != helper.to_str().unwrap_or_default()
            || role != "role"
            || !self.current_helper()
        {
            return false;
        }
        match operation.as_str() {
            "context" | "report" => ["context", "context_index", "context_page", "report"]
                .iter()
                .any(|operation| {
                    crate::permissions::is_direct_role_command(
                        Provider::Claude,
                        "Bash",
                        input,
                        helper,
                        operation,
                    )
                }),
            "acknowledge-guidance" if self.role == RoleKind::Manager => {
                matches!(rest, [flag,id] if flag == "--guidance" && !id.starts_with('-'))
            }
            "propose-transition" if self.role == RoleKind::Manager => {
                rest.len() >= 6
                    && rest.len() % 2 == 0
                    && rest[0] == "--operation-id"
                    && rest[2] == "--phase"
                    && rest[4..]
                        .chunks_exact(2)
                        .all(|pair| pair[0] == "--evidence")
                    && rest.iter().skip(1).step_by(2).all(|s| !s.starts_with('-'))
            }
            op => {
                let permitted = match self.role {
                    RoleKind::Manager => matches!(
                        op,
                        "record-explorer-decision"
                            | "configure-lanes"
                            | "request-integration"
                            | "select-checks"
                            | "submit-conformance"
                    ),
                    RoleKind::Implementer => op == "yield-lane",
                    _ => false,
                };
                permitted
                    && matches!(rest, [flag,body] if flag == "--json"
                    && serde_json::from_str::<Value>(body).is_ok_and(|v| v.is_object()))
            }
        }
    }

    // The service separately requires the exact pending first turn and rejects replays.
    fn probe_command(&self, script: &str) -> bool {
        let prefix = format!(
            "/bin/cat -- {}.agentpane-main-",
            shell_quote(&format!("{}/", self.root.display())).trim_end_matches('\'')
        );
        let Some(id) = script.strip_prefix(&prefix).and_then(|s| s.get(..32)) else {
            return false;
        };
        if !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        let challenge = self.root.join(format!(".agentpane-main-{id}-challenge"));
        if !challenge
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.nlink() == 1 && m.len() == 32)
        {
            return false;
        }
        let read = shell_quote(&challenge.to_string_lossy());
        let mut expected = format!("/bin/cat -- {read}");
        if self.role == RoleKind::Implementer {
            let writer = self.root.join(format!(".agentpane-main-{id}-first"));
            if !writer
                .symlink_metadata()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                return false;
            }
            expected.push_str(&format!(
                " && /bin/cp -- {read} {}",
                shell_quote(&writer.to_string_lossy())
            ));
        }
        script == expected
    }
}

// The credential and live generation have already been checked by the hook transaction.
// Reuse that transaction so the next invocation sees this tool before another can start.
pub(crate) fn require_main_probe_authority(
    connection: &Connection,
    context: &HookInvocation,
    payload: &Value,
) -> Result<()> {
    let Some((revision, role, helper, key, resumes, current)) = connection.query_row(
        "SELECT json_extract(s.launch_config_json,'$.security_policy.claude_main_guard'),
           json_extract(s.launch_config_json,'$.role'),
           json_extract(s.launch_config_json,'$.security_policy.checkout_scope.helper_executable.canonical_path'),
           s.capability_key,s.resume_count,
           s.role_generation_id=?2 AND s.transcript_epoch=?3 AND s.native_session_id IS NOT NULL
             AND s.native_session_id IS ?4 AND s.status='running'
             AND EXISTS(SELECT 1 FROM role_generations g JOIN attempts a ON a.id=g.attempt_id
               JOIN tasks t ON t.id=a.task_id WHERE g.id=s.role_generation_id AND g.attempt_id=?5
               AND g.role=json_extract(s.launch_config_json,'$.role') AND g.status='running'
               AND t.lifecycle='in_progress' AND t.archived_at IS NULL)
             AND NOT EXISTS(SELECT 1 FROM controls stop WHERE stop.attempt_id=?5
               AND stop.kind IN ('cancel','pause_now') AND stop.state IN ('requested','draining'))
         FROM sessions s WHERE s.id=?1
           AND json_type(s.launch_config_json,'$.security_policy.claude_main_guard') IS NOT NULL",
        params![context.session_id,context.role_generation_id,context.transcript_epoch,
            payload["session_id"].as_str(),context.attempt_id],
        |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,
            row.get::<_,String>(3)?,row.get::<_,i64>(4)?,row.get::<_,bool>(5)?)),
    ).optional()? else {
        return Ok(());
    };
    ensure!(
        revision == REVISION && current,
        "This Claude session is no longer active for the original folder"
    );
    let control: Option<(String, String)> = connection
        .query_row(
            "SELECT c.state,c.payload_json FROM controls c WHERE c.attempt_id=?1
           AND c.kind='main_checkout_verify' AND json_extract(c.payload_json,'$.session_id')=?2
           ORDER BY c.rowid DESC LIMIT 1",
            params![context.attempt_id, context.session_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((state, json)) = control {
        let check: Value = serde_json::from_str(&json)?;
        ensure!(
            check["actor"] == role
                && check["capability_key"] == key
                && check["role_generation_id"] == context.role_generation_id,
            "This Claude folder check belongs to another session"
        );
        if state == "native_running" {
            let pausing: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1
                   AND kind='pause_after_role' AND state IN ('requested','draining'))",
                [&context.attempt_id],
                |row| row.get(0),
            )?;
            let first = check["phase"] == "first" && check["turns_reserved"] == 1 && resumes == 0;
            let recall = check["phase"] == "recall"
                && check["turns_reserved"] == 2
                && resumes == 1
                && check["first_turn_complete"] == true
                && role != "final_verifier";
            ensure!(
                !pausing
                    && (first || recall)
                    && check["transcript_epoch"] == context.transcript_epoch
                    && check["observation_request"]["qualification_contract"] == "functional-v2"
                    && check["deadline_at"]
                        .as_str()
                        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                        .is_some_and(|deadline| deadline > chrono::Utc::now()),
                "This Claude folder check stopped or expired"
            );
            let command = check["observation_request"]["command"]
                .as_str()
                .context("Missing approved folder check")?;
            let prior: Option<String> = connection
                .query_row(
                    "SELECT json_extract(payload_json,'$.tool_input') FROM hook_events
                   WHERE session_id=?1 AND role_generation_id=?2 AND native_session_id=?3
                     AND event_name='PreToolUse' ORDER BY rowid DESC LIMIT 1",
                    params![
                        context.session_id,
                        context.role_generation_id,
                        payload["session_id"].as_str()
                    ],
                    |row| row.get(0),
                )
                .optional()?;
            let prior: Option<Value> = prior.as_deref().map(serde_json::from_str).transpose()?;
            ensure!(
                diagnostic_operation(
                    payload,
                    Path::new(&helper),
                    command,
                    prior.as_ref(),
                    recall,
                    role == "final_verifier"
                ),
                "Claude can only run the approved folder check for this turn"
            );
            return Ok(());
        }
        ensure!(
            state == "finished"
                && check["coding_started"] == true
                && check["transcript_epoch"] != context.transcript_epoch,
            "This Claude folder check has no permission to start ordinary work"
        );
    }
    // A newly launched role may use a matching published check from a different
    // session. A retained diagnostic also needs the explicit transition above.
    let ordinary: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts a JOIN sessions s ON s.id=?2
           JOIN capabilities proof ON proof.config_hash=s.capability_key
           WHERE a.id=?1 AND a.status='running' AND proof.mode='main_checkout'
             AND proof.status='supported' AND proof.role=?3
             AND json_extract(proof.proof_json,'$.scope_hash')=json_extract(s.launch_config_json,'$.security_policy.checkout_scope_hash')
             AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=a.id AND c.kind='main_checkout_verify'
               AND c.state IN ('native_requested','native_running','native_stopping','awaiting_native_evidence'))
             AND (?3!='implementer' OR (a.phase='implementation' AND a.plan_approved_at IS NOT NULL AND (
               EXISTS(SELECT 1 FROM trip_structured_plans p WHERE p.id=a.structured_plan_id AND p.plan_hash=a.plan_hash
                 AND p.approved_at IS NOT NULL AND p.implementation_authorized_at IS NOT NULL)
               OR (a.structured_plan_id IS NULL AND EXISTS(SELECT 1 FROM rework_intents r
                 JOIN attempts parent ON parent.id=r.parent_attempt_id AND parent.task_id=a.task_id
                 WHERE r.new_attempt_id=a.id AND r.parent_attempt_id=a.parent_attempt_id AND r.state='completed'
                   AND r.carry_plan_approval=1 AND parent.plan_hash=a.plan_hash))))))",
        params![context.attempt_id,context.session_id,role], |row| row.get(0),
    )?;
    let input = &payload["tool_input"];
    ensure!(
        ordinary
            && !input["command"]
                .as_str()
                .is_some_and(|s| s.starts_with("/bin/cat -- "))
            && crate::permissions::direct_functional_report(
                Provider::Claude,
                "Bash",
                input,
                Path::new(&helper)
            )
            .is_none(),
        "This Claude session cannot perform that action. Check the folder and task approvals."
    );
    Ok(())
}

fn diagnostic_operation(
    payload: &Value,
    helper: &Path,
    observation: &str,
    prior: Option<&Value>,
    recall: bool,
    fresh_final: bool,
) -> bool {
    let input = &payload["tool_input"];
    let Some(command) = bash_command(input).filter(|_| payload["tool_name"] == "Bash") else {
        return false;
    };
    let context = |input| {
        crate::permissions::is_direct_role_command(
            Provider::Claude,
            "Bash",
            input,
            helper,
            "context",
        )
    };
    let filter = |script: &str| {
        script.starts_with(&format!(
            "{} role context | /usr/bin/grep ",
            shell_quote(&helper.to_string_lossy())
        )) && crate::permissions::is_filtered_role_context_command(script, helper)
    };
    let observed = prior.and_then(bash_command) == Some(observation);
    let after_context =
        prior.is_some_and(|value| context(value) || bash_command(value).is_some_and(filter));
    if !recall
        && (prior.is_none() || after_context)
        && (context(input) || (after_context && (filter(command) || command == observation)))
    {
        return true;
    }
    if prior.is_some() && !after_context && !observed {
        return false;
    }
    let Some(report) =
        crate::permissions::direct_functional_report(Provider::Claude, "Bash", input, helper)
    else {
        return false;
    };
    let result = &report.metadata["validation_observation"]["functional"];
    match result["status"].as_str() {
        Some("failed" | "missing_context") => true,
        Some("passed") => {
            observed
                && ((recall && result["session_mode"] == "retained")
                    || (fresh_final && result["session_mode"] == "fresh"))
        }
        _ => false,
    }
}
