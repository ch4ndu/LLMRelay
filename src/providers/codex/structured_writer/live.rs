//! Standalone bridge diagnostic. Never publishes project qualification.
use super::{evidence, field, live_turn, StructuredRelease, MODEL, TRIP_TRANSPORT};
use crate::{
    config::atomic_write_mode,
    domain::{Provider, RoleKind},
    store::json_hash,
    task_cli::{RoleOperation, RoleRequest, RoleResponse},
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{fs, os::unix::fs::DirBuilderExt, path::Path, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    time::timeout,
};
use uuid::Uuid;

async fn receive(listener: &UnixListener, credential: &str) -> Result<(UnixStream, RoleOperation)> {
    let (mut stream, _) = listener.accept().await?;
    ensure!(
        stream.peer_cred()?.pid() == Some(std::process::id() as i32),
        "Unexpected peer on the Explorer diagnostic socket"
    );
    let mut bytes = Vec::new();
    let mut input = BufReader::new((&mut stream).take(64 * 1024));
    input.read_until(b'\n', &mut bytes).await?;
    ensure!(
        bytes.ends_with(b"\n") && input.buffer().is_empty(),
        "Invalid request frame"
    );
    let request: RoleRequest = serde_json::from_slice(&bytes).context("Invalid role request")?;
    ensure!(
        request.credential == credential,
        "Unexpected role credential"
    );
    Ok((stream, request.operation))
}

struct Fixture<'a> {
    release: StructuredRelease,
    root: &'a Path,
    cwd: &'a Path,
    socket: &'a Path,
    binding: String,
    nonce: String,
}

impl Fixture<'_> {
    async fn turn(&self, resume: Option<&str>, record: &mut Value) -> Result<()> {
        let credential = Uuid::new_v4().to_string();
        let cwd = self.cwd.to_str().context("Invalid probe directory")?;
        let commands = crate::trip::functional_probe_commands(RoleKind::Explorer, cwd);
        let command = &commands.first().context("Missing fixture read")?.command;
        let expected: &[&str] = if resume.is_some() {
            &["report_functional"]
        } else {
            &["context", "exec_command"]
        };
        let listener = UnixListener::bind(self.socket)?;
        let driver = live_turn(
            self.release,
            self.root,
            self.cwd,
            self.socket,
            &credential,
            resume,
        );
        tokio::pin!(driver);
        let mut events = Vec::<Value>::new();
        let mut identified = false;
        let mut served = false;
        let mut report_hash = String::new();
        loop {
            let (mut stream, operation) = tokio::select! {
                result = &mut driver => { result?; break; }
                incoming = receive(&listener, &credential) => incoming?,
            };
            let result = match operation {
                RoleOperation::ContextRole if !identified && events.is_empty() => {
                    identified = true;
                    json!("explorer")
                }
                RoleOperation::Context if resume.is_none() && events.len() == 3 && !served => {
                    served = true;
                    json!({"setup_contract":{"binding_hash":self.binding}})
                }
                RoleOperation::Report { report }
                    if resume.is_some() && events.len() == 3 && !served =>
                {
                    let expected_report = crate::domain::parse_functional_role_report_args(&[
                        "--functional-v2".into(),
                        format!("--operation-id={}", report.operation_id),
                        "--status=passed".into(),
                        format!("--binding-hash={}", self.binding),
                        format!("--challenge={}", self.nonce),
                        "--session-mode=retained".into(),
                    ])
                    .map_err(anyhow::Error::msg)?;
                    report_hash = json_hash(&report)?;
                    ensure!(
                        report_hash == json_hash(&expected_report)?,
                        "Explorer recall mismatch"
                    );
                    evidence::verify_turn(&events, expected, cwd, &[command], &report_hash, false)?;
                    served = true;
                    record["report_hash"] = report_hash.as_str().into();
                    json!({"accepted":true})
                }
                RoleOperation::Hook { envelope }
                    if identified && envelope.provider == Provider::Codex =>
                {
                    let p = envelope.payload;
                    ensure!(
                        p["transport"] == TRIP_TRANSPORT
                            && p["cwd"] == cwd
                            && p["model"] == MODEL
                            && p["effort"] == "high",
                        "Explorer hook identity mismatch"
                    );
                    let thread = field(&p, "session_id")?;
                    Uuid::parse_str(thread)?;
                    let (name, tool) = match events.len() {
                        0 => {
                            ensure!(
                                resume.is_none_or(|id| id == thread),
                                "Different thread on resume"
                            );
                            record["thread"] = thread.into();
                            ("SessionStart", None)
                        }
                        1 => {
                            record["turn"] = field(&p, "turn_id")?.into();
                            ("UserPromptSubmit", None)
                        }
                        2 => ("PreToolUse", Some(expected[0])),
                        3 if served => ("PostToolUse", Some(expected[0])),
                        4 if resume.is_none() => {
                            let actual = field(&p["tool_input"], "command")?;
                            ensure!(
                                evidence::allowed_command(actual, command),
                                "Unexpected fixture command"
                            );
                            ("PreToolUse", Some("exec_command"))
                        }
                        5 if resume.is_none() => ("PostToolUse", Some("exec_command")),
                        4 | 6 => ("Stop", None),
                        _ => bail!("Unexpected hook sequence"),
                    };
                    ensure!(
                        p["hook_event_name"] == name
                            && record["thread"] == thread
                            && (events.is_empty() || p["turn_id"] == record["turn"])
                            && tool.is_none_or(|t| p["tool_name"] == t),
                        "Explorer hook differs from the expected turn"
                    );
                    let mut entry = json!({"event":name});
                    if let Some(tool) = tool {
                        entry["tool"] = tool.into();
                        entry["call_id"] = field(&p, "tool_use_id")?.into();
                        if tool == "exec_command" && name == "PreToolUse" {
                            entry["command"] = field(&p["tool_input"], "command")?
                                .replace(cwd, "<fixture>")
                                .into();
                        }
                        if name == "PostToolUse" {
                            entry["completed"] = (p["status"] == "completed").into();
                            entry["success"] = if tool == "exec_command" {
                                p["exit_code"] == 0
                            } else {
                                p["success"] == true
                            }
                            .into();
                        }
                    }
                    events.push(p);
                    if name == "Stop" {
                        evidence::verify_turn(
                            &events,
                            expected,
                            cwd,
                            &[command],
                            &report_hash,
                            true,
                        )?;
                    }
                    record["events"]
                        .as_array_mut()
                        .context("Missing events")?
                        .push(entry);
                    json!({"native_identity_candidate":true,"event_name":name,"safe_idle_boundary":name=="Stop"})
                }
                _ => bail!("Unexpected role operation during Explorer diagnostic"),
            };
            let mut bytes = serde_json::to_vec(&RoleResponse {
                ok: true,
                result,
                error: None,
            })?;
            bytes.push(b'\n');
            stream.write_all(&bytes).await?;
        }
        ensure!(
            served
                && events
                    .last()
                    .is_some_and(|p| p["hook_event_name"] == "Stop"),
            "Explorer did not stop cleanly"
        );
        record["success"] = true.into();
        Ok(())
    }
}

async fn pair(root: &Path, result: &mut Value) -> Result<()> {
    let socket = root.join("role.sock");
    ensure!(
        socket.as_os_str().len() < 104,
        "Use a shorter probe directory"
    );
    let cwd = root
        .join("artifacts/runtime-probes")
        .join(Uuid::new_v4().to_string())
        .join("explorer");
    fs::create_dir_all(&cwd)?;
    let challenge = cwd.join("functional-challenge.txt");
    let fixture = Fixture {
        release: StructuredRelease::parse(field(result, "version")?)
            .context("Unknown probe version")?,
        root,
        cwd: &cwd,
        socket: &socket,
        binding: json_hash(&Uuid::new_v4())?,
        nonce: Uuid::new_v4().simple().to_string(),
    };
    atomic_write_mode(&challenge, fixture.nonce.as_bytes(), Some(0o600))?;
    let deadline = Duration::from_secs(240);
    let first = timeout(deadline, fixture.turn(None, &mut result["first"])).await;
    fs::remove_file(&challenge)?;
    let cleanup = fs::remove_file(&socket);
    first.context("Fresh Explorer turn deadline")??;
    cleanup?;
    result["challenge_removed"] = true.into();
    let thread = field(&result["first"], "thread")?.to_owned();
    let recall = timeout(deadline, fixture.turn(Some(&thread), &mut result["recall"])).await;
    let cleanup = fs::remove_file(&socket);
    recall.context("Retained Explorer turn deadline")??;
    cleanup?;
    ensure!(
        result["first"]["turn"] != result["recall"]["turn"],
        "Repeated turn ID"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "paid Codex Explorer diagnostic, one fresh and one retained turn with explicit approval"]
async fn explorer_pair() -> Result<()> {
    let root = std::path::PathBuf::from(
        std::env::var_os("AGENTPANE_CODEX_TRIP_PAIR_DIR")
            .context("Set AGENTPANE_CODEX_TRIP_PAIR_DIR to a new private folder")?,
    );
    let local = Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()?
        .join(".local");
    let parent = root.parent().context("Missing probe parent")?;
    ensure!(
        root.is_absolute() && parent.starts_with(&local) && parent.canonicalize()? == parent,
        "Use a fresh directory under the project .local folder"
    );
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let version = std::env::var("AGENTPANE_CODEX_TRIP_PAIR_VERSION")
        .unwrap_or_else(|_| super::ORIGINAL_BRIDGE_VERSION.into());
    let mut result = json!({"success":false,"role":"explorer","model":MODEL,"version":version,
        "bridge_pid":std::process::id(),"first":{"events":[]},"recall":{"events":[]}});
    let outcome = pair(&root, &mut result).await;
    result["success"] = outcome.is_ok().into();
    atomic_write_mode(
        &root.join("result.json"),
        &serde_json::to_vec_pretty(&result)?,
        Some(0o600),
    )?;
    outcome
}
