use super::*;
use futures_util::{SinkExt, StreamExt};
use sha2::{Digest, Sha256};
use std::os::unix::fs::DirBuilderExt;
use tokio::net::{UnixListener, UnixStream};
use tokio_tungstenite::{
    accept_async_with_config,
    tungstenite::{protocol::WebSocketConfig, Message},
    WebSocketStream,
};

mod display;
#[cfg(all(test, target_os = "macos"))]
mod smoke;

// The TUI talks only to this adapter. It has no provider credentials, role
// credential, app-server descriptor, local history or arbitrary RPC channel.
pub(super) struct ManagerTerminal {
    socket: WebSocketStream<UnixStream>,
    child: tokio::process::Child,
    _home: DisplayHome,
    launch: Value,
    init: Value,
    seen: BTreeMap<uuid::Uuid, [u8; 32]>,
    pending: Option<(String, Value)>,
}

struct DisplayHome(PathBuf);

pub(super) struct TurnRequest {
    pub(super) params: Value,
    pub(super) terminal_id: Option<Value>,
    pub(super) notice: Option<String>,
    pub(super) phone: Option<Value>,
}

impl TurnRequest {
    pub(super) fn initial(thread: &str, prompt: &str, effort: &str) -> Self {
        Self {
            params: json!({"threadId":thread, "input":[{"type":"text","text":prompt}],
                "effort":effort,"clientUserMessageId":uuid::Uuid::new_v4()}),
            terminal_id: None,
            notice: None,
            phone: None,
        }
    }

    pub(super) fn from_phone(
        result: &Value,
        thread: &str,
        prior: &str,
        effort: &str,
    ) -> Result<Self> {
        ensure!(
            field(result, "thread")? == thread && field(result, "prior")? == prior,
            "The Manager question changed before delivery"
        );
        let text = result["text"]
            .as_str()
            .filter(|value| {
                crate::mobile::summary::text(value) && !value.trim_start().starts_with('/')
            })
            .context("Invalid Manager reply")?;
        let mut request = Self::initial(thread, text, effort);
        request.phone = Some(json!({
            "id":field(result,"id")?, "nonce":field(result,"nonce")?,
            "prior":prior, "digest":crate::store::json_hash(&text)?,
        }));
        Ok(request)
    }
}

impl Role {
    // Only this read-only wait can be cancelled by keyboard input. Once a
    // notification wins the race, finish the claim before reading more input.
    async fn wait_for_manager_notice(&self) -> Result<()> {
        let request = RoleRequest {
            credential: self.credential.clone(),
            operation: RoleOperation::WaitForManagerNotice,
        };
        let response = task_cli::request(&self.socket, &request).await?;
        ensure!(response.result.is_null(), "Unexpected Manager notification");
        Ok(())
    }

    async fn claim_manager_notice(&self, prior: &str) -> Result<Option<TurnRequest>> {
        let result = self.call(RoleOperation::ClaimManagerNotice).await?;
        if result.is_object() {
            return TurnRequest::from_phone(&result, &self.thread, prior, self.effort).map(Some);
        }
        let Some(text) = serde_json::from_value::<Option<String>>(result)? else {
            return Ok(None);
        };
        ensure!(
            !text.trim().is_empty() && text.len() <= 64 * 1024 && !text.contains('\0'),
            "Invalid Manager notice"
        );
        let mut request = TurnRequest::initial(&self.thread, &text, self.effort);
        request.notice = Some(text);
        Ok(Some(request))
    }
}

impl Drop for DisplayHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(target_os = "macos")]
fn authenticate(stream: &UnixStream, pid: u32) -> Result<()> {
    let token = crate::control::AuditToken::from_stream(stream)?;
    ensure!(
        token.same_user_pid()? == pid,
        "Wrong Manager terminal process"
    );
    token.validate_live()
}

#[cfg(not(target_os = "macos"))]
fn authenticate(_: &UnixStream, _: u32) -> Result<()> {
    bail!("The Codex Manager terminal requires macOS")
}

impl ManagerTerminal {
    pub(super) async fn open(
        executable: &Path,
        version: &str,
        parent: &Path,
        launch: Value,
        mut init: Value,
    ) -> Result<Self> {
        let thread = field(&launch["thread"], "id")?;
        uuid::Uuid::parse_str(thread)?;
        let root = parent.join(uuid::Uuid::new_v4().simple().to_string());
        std::fs::DirBuilder::new().mode(0o700).create(&root)?;
        let home = DisplayHome(root);
        let address = home.0.join("ui");
        let listener = UnixListener::bind(&address)?;
        init["codexHome"] = json!(home.0);
        let mut child = Command::new(executable)
            .args([
                "--remote",
                &format!("unix://{}", address.display()),
                "resume",
                thread,
            ])
            .current_dir(&home.0)
            .env_clear()
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .env("LANG", "en_US.UTF-8")
            .env("PATH", "/usr/bin:/bin")
            .env("EDITOR", "/usr/bin/false")
            .env("VISUAL", "/usr/bin/false")
            .env("HOME", &home.0)
            .env("CODEX_HOME", &home.0)
            .env("TMPDIR", &home.0)
            .kill_on_drop(true)
            .spawn()?;
        let (stream, _) = tokio::select! {
            peer = listener.accept() => peer?,
            status = child.wait() => bail!("Manager terminal quit before connecting ({})", status?),
        };
        authenticate(&stream, child.id().context("Manager terminal exited")?)?;
        drop(listener);
        std::fs::remove_file(address)?;
        let config = WebSocketConfig {
            max_message_size: Some(128 * 1024),
            max_frame_size: Some(128 * 1024),
            ..Default::default()
        };
        let socket = accept_async_with_config(stream, Some(config)).await?;
        let mut terminal = Self {
            socket,
            child,
            _home: home,
            launch,
            init,
            seen: BTreeMap::new(),
            pending: None,
        };
        terminal.handshake(version).await?;
        Ok(terminal)
    }

    async fn send(&mut self, value: Value) -> Result<()> {
        timeout(
            Duration::from_secs(5),
            self.socket.send(Message::Text(value.to_string())),
        )
        .await
        .context("Manager terminal stopped responding")??;
        Ok(())
    }

    async fn reject(&mut self, id: &Value) -> Result<()> {
        self.send(json!({"id":id,"error":{"code":-32601,
            "message":"This Manager accepts text for its current task. Use AgentPane for task controls and approvals."}})).await
    }

    async fn metadata(&mut self, frame: &Value) -> Result<bool> {
        let method = field(frame, "method")?;
        let Some(result) = display::reply(method, &frame["params"], &self.launch, &self.init)
        else {
            self.reject(&frame["id"]).await?;
            return Ok(false);
        };
        self.send(json!({"id":frame["id"],"result":result})).await?;
        Ok(true)
    }

    async fn handshake(&mut self, version: &str) -> Result<()> {
        let hello = receive(&mut self.socket).await?;
        let client = &hello["params"]["clientInfo"];
        ensure!(
            hello["method"] == "initialize"
                && client["name"] == "codex-tui"
                && client["version"] == version.trim_start_matches("codex-cli ")
                && self.metadata(&hello).await?,
            "Incompatible Manager terminal"
        );
        let ready = receive(&mut self.socket).await?;
        ensure!(
            ready["method"] == "initialized" && ready.get("id").is_none(),
            "Missing terminal initialization"
        );
        let mut resumed = false;
        // This exact TUI reads an initial history page, then checks the bound
        // thread for the latest turn. Starting earlier loses turn/started.
        for _ in 0..128 {
            let frame = receive(&mut self.socket).await?;
            if self.metadata(&frame).await? {
                resumed |= frame["method"] == "thread/resume";
                if resumed
                    && frame["method"] == "thread/turns/list"
                    && frame["params"]["limit"] == 1
                {
                    return Ok(());
                }
            }
        }
        bail!("Manager terminal did not open the task thread")
    }

    fn thread(&self) -> &Value {
        &self.launch["thread"]["id"]
    }

    pub(super) async fn turn(&mut self, turn: &str, started: bool) -> Result<()> {
        let method = if started {
            "turn/started"
        } else {
            "turn/completed"
        };
        self.send(json!({"method":method,"params":{"threadId":self.thread(),"turn":visible_turn(turn,started)}})).await
    }

    pub(super) async fn acknowledge(&mut self, id: &Value, turn: &str) -> Result<()> {
        self.send(json!({"id":id,"result":{"turn":visible_turn(turn,true)}}))
            .await
    }

    // The TUI clears pending input when the provider echoes a user item.
    // Do not display the service prompt, other turns, or injected context.
    pub(super) async fn echo(&mut self, method: &str, turn: &str, payload: &Value) -> Result<()> {
        let item = &payload["item"];
        let Some(client) = item["clientId"]
            .as_str()
            .and_then(|s| uuid::Uuid::parse_str(s).ok())
        else {
            return Ok(());
        };
        let Some(expected) = self.seen.get(&client) else {
            return Ok(());
        };
        let Some([content]) = item["content"].as_array().map(Vec::as_slice) else {
            return Ok(());
        };
        let Some(text) = content["text"].as_str() else {
            return Ok(());
        };
        if content["type"] != "text" || Sha256::digest(text.as_bytes())[..] != expected[..] {
            return Ok(());
        }
        let message = json!({"type":"userMessage","id":field(item,"id")?,"clientId":client,
            "content":[{"type":"text","text":visible_text(text),"text_elements":[]}]});
        let mut params = self.item_params(method, turn, payload)?;
        params["item"] = message;
        self.send(json!({"method":method,"params":params})).await
    }

    fn item_params(&self, method: &str, turn: &str, payload: &Value) -> Result<Value> {
        let mut params = json!({"threadId":self.thread(),"turnId":turn});
        let time = match method {
            "item/started" => "startedAtMs",
            "item/completed" => "completedAtMs",
            _ => return Ok(params),
        };
        params[time] = json!(payload[time]
            .as_i64()
            .context("Missing terminal item timestamp")?);
        Ok(params)
    }

    pub(super) async fn assistant(
        &mut self,
        method: &str,
        turn: &str,
        payload: &Value,
    ) -> Result<()> {
        let mut params = self.item_params(method, turn, payload)?;
        if method == "item/agentMessage/delta" {
            params["itemId"] = json!(field(payload, "itemId")?);
            params["delta"] = json!(visible_text(
                payload["delta"].as_str().context("Missing Manager text")?
            ));
        } else {
            let item = &payload["item"];
            params["item"] = json!({"id":field(item,"id")?,"type":"agentMessage",
                "text":visible_text(item["text"].as_str().unwrap_or_default())});
        }
        self.send(json!({"method":method, "params":params})).await
    }

    // Read readiness is cancellation-safe. Once a server line has begun,
    // finish reading it even if the terminal sends a message concurrently.
    pub(super) async fn next_frame<W: AsyncWrite + Unpin, R: AsyncRead + Unpin>(
        &mut self,
        server: &mut Server<W, R>,
        turn: &str,
        accept_input: bool,
    ) -> Result<Value> {
        loop {
            tokio::select! {
                ready = server.output.fill_buf() => {
                    ready?;
                    let frame = server.frame().await?;
                    if !self.steer_response(&frame, turn).await? {
                        return Ok(frame);
                    }
                }
                request = receive(&mut self.socket) => {
                    let request = request?;
                    if request["method"] == "turn/start" {
                        self.send(json!({"id":request["id"],"error":{"code":-32000,
                            "message":"The Manager started working before your message arrived. Your message wasn’t sent. Send it again to redirect the Manager."}})).await?;
                        continue;
                    }
                    if request["method"] != "turn/steer" {
                        self.metadata(&request).await?;
                        continue;
                    }
                    if accept_input && self.pending.is_none() {
                        if let Some(params) = self.input(&request, Some(turn)) {
                            let id = uuid::Uuid::new_v4().to_string();
                            server.send(&json!({"id":id,"method":"turn/steer","params":params})).await?;
                            self.pending = Some((id,request["id"].clone()));
                            continue;
                        }
                    }
                    self.reject(&request["id"]).await?;
                }
            }
        }
    }

    async fn steer_response(&mut self, frame: &Value, turn: &str) -> Result<bool> {
        let Some((id, request)) = &self.pending else {
            return Ok(false);
        };
        if frame["id"] != *id || frame.get("method").is_some() {
            return Ok(false);
        }
        let request = request.clone();
        self.pending = None;
        if !turn.is_empty() && frame.get("error").is_none() && frame["result"]["turnId"] == turn {
            self.send(json!({"id":request,"result":{"turnId":turn}}))
                .await?;
        } else {
            self.send(json!({"id":request,"error":{"code":-32000,
                "message":"The Manager did not confirm this message. Check the task before sending again."}})).await?;
        }
        Ok(true)
    }

    pub(super) async fn next_prompt<W: AsyncWrite + Unpin, R: AsyncRead + Unpin>(
        &mut self,
        server: &mut Server<W, R>,
        last_turn: &str,
        role: &Role,
    ) -> Result<TurnRequest> {
        ensure!(self.thread() == &role.thread, "Different Manager thread");
        let mut notice = std::pin::pin!(role.wait_for_manager_notice());
        loop {
            tokio::select! {
                ready = server.output.fill_buf() => {
                    ready?;
                    let frame = server.frame().await?;
                    // A steer racing completion can no longer apply to a new turn.
                    if !self.steer_response(&frame, "").await? {
                        ensure!(passive(&frame) || turn_notice(&frame,field(&self.launch["thread"],"id")?,last_turn),
                            "Unexpected work while waiting for Manager input");
                    }
                }
                request = receive(&mut self.socket) => {
                    let request = request?;
                    if self.pending.is_none() {
                        if let Some(params) = self.input(&request,None) {
                            return Ok(TurnRequest {
                                params,
                                terminal_id: Some(request["id"].clone()),
                                notice: None,
                                phone: None,
                            });
                        }
                    }
                    self.metadata(&request).await?;
                }
                ready = &mut notice, if self.pending.is_none() => {
                    ready?;
                    if let Some(request) = role.claim_manager_notice(last_turn).await? {
                        return Ok(request);
                    }
                    notice.set(role.wait_for_manager_notice());
                }
            }
        }
    }

    fn input(&mut self, request: &Value, turn: Option<&str>) -> Option<Value> {
        text_params(
            request,
            self.launch["thread"]["id"].as_str()?,
            turn,
            self.launch["reasoningEffort"].as_str()?,
            &mut self.seen,
        )
    }

    pub(super) async fn close(mut self) {
        let _ = timeout(Duration::from_secs(1), self.socket.close(None)).await;
        if timeout(Duration::from_secs(2), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.kill().await;
        }
    }
}

// Called only for a confirmed Manager report. A repair capsule also uses
// needs_input, but the coordinator consumes that as an automatic handoff.
pub(super) fn asks_for_reply(args: &Value) -> Result<bool> {
    let Some(RoleOperation::Report { report }) =
        trip_tools::operation(crate::domain::RoleKind::Manager, "report", args)?
    else {
        bail!("Missing accepted Manager report");
    };
    Ok(report.outcome == "needs_input" && report.metadata.get("implementation_capsule").is_none())
}

async fn receive(socket: &mut WebSocketStream<UnixStream>) -> Result<Value> {
    loop {
        match socket.next().await.context("Manager terminal closed")?? {
            Message::Text(text) => {
                let frame: Value = serde_json::from_str(&text)?;
                ensure!(
                    frame["id"].is_i64()
                        || frame["id"].as_str().is_some_and(|id| id.len() <= 128)
                        || (frame["method"] == "initialized" && frame.get("id").is_none()),
                    "Invalid terminal request"
                );
                return Ok(frame);
            }
            Message::Ping(_) | Message::Pong(_) => continue,
            _ => bail!("Manager terminal disconnected"),
        }
    }
}

fn visible_text(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

fn visible_turn(id: &str, started: bool) -> Value {
    json!({"id":id,"items":[],"status": if started {"inProgress"} else {"completed"},"error":null})
}

// Reconstruct only a bound text message. No TUI-supplied permissions, model
// selection, paths, tool results or additional context cross this boundary.
fn text_params(
    request: &Value,
    thread: &str,
    turn: Option<&str>,
    effort: &str,
    seen: &mut BTreeMap<uuid::Uuid, [u8; 32]>,
) -> Option<Value> {
    let params = &request["params"];
    if !matches!(effort, "medium" | "high" | "ultra")
        || params["threadId"] != thread
        || seen.len() >= 4096
    {
        return None;
    }
    let id = uuid::Uuid::parse_str(params["clientUserMessageId"].as_str()?).ok()?;
    let [item] = params["input"].as_array()?.as_slice() else {
        return None;
    };
    let text = item["text"].as_str()?;
    if item["type"] != "text"
        || text.trim().is_empty()
        || text.len() > 64 * 1024
        || text.contains('\0')
        || (!item["text_elements"].is_null() && item["text_elements"] != json!([]))
        || seen.contains_key(&id)
    {
        return None;
    }
    let mut input =
        json!({"threadId":thread,"clientUserMessageId":id,"input":[{"type":"text","text":text}]});
    match turn {
        Some(active) if request["method"] == "turn/steer" && params["expectedTurnId"] == active => {
            input["expectedTurnId"] = json!(active)
        }
        None if request["method"] == "turn/start" && params["expectedTurnId"].is_null() => {
            input["effort"] = json!(effort)
        }
        _ => return None,
    }
    seen.insert(id, Sha256::digest(text.as_bytes()).into());
    Some(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_text_uses_the_mobile_byte_limit_independently_of_ids() -> Result<()> {
        let mut claim = json!({"thread":"thread","prior":"turn","id":"answer","nonce":"once"});
        let parse = |input: &Value| TurnRequest::from_phone(input, "thread", "turn", "high");
        assert!(parse(&claim).is_err());
        for body in [
            "a".repeat(256),
            "b".repeat(257),
            "é".repeat(4096),
            format!(" {}\n", "x".repeat(8190)),
        ] {
            claim["text"] = json!(body);
            let request = parse(&claim)?;
            assert_eq!(request.params["input"][0]["text"], body);
            assert_eq!(
                request.phone.unwrap()["digest"],
                crate::store::json_hash(&body)?
            );
        }
        for value in [
            Value::Null,
            json!(7),
            json!([]),
            json!("  \n"),
            json!(""),
            json!("x".repeat(8193)),
            json!(format!("{}x", "é".repeat(4096))),
        ] {
            claim["text"] = value;
            assert!(parse(&claim).is_err());
        }
        claim["text"] = json!("Continue");
        for key in ["id", "nonce"] {
            let mut invalid = claim.clone();
            invalid[key] = json!("x".repeat(257));
            assert!(parse(&invalid).is_err());
        }
        Ok(())
    }

    #[test]
    fn private_reply_preserves_thread_and_effort_and_keeps_proof_local() -> Result<()> {
        let claim = json!({"thread":"thread","prior":"turn","text":"Continue",
            "id":"answer","nonce":"one-use"});
        for effort in ["medium", "high", "ultra"] {
            let request = TurnRequest::from_phone(&claim, "thread", "turn", effort)?;
            assert_eq!(request.params["threadId"], "thread");
            assert_eq!(request.params["effort"], effort);
            assert_eq!(
                request.params["input"],
                json!([{"type":"text","text":"Continue"}])
            );
            assert!(!request.params.to_string().contains("one-use"));
            assert!(request.notice.is_none() && request.terminal_id.is_none());
            let proof = request.phone.unwrap();
            assert_eq!(proof["nonce"], "one-use");
            assert!(!proof.to_string().contains("Continue"));
            assert!(TurnRequest::from_phone(&claim, "other", "turn", effort).is_err());
            assert!(TurnRequest::from_phone(&claim, "thread", "next", effort).is_err());
        }
        Ok(())
    }

    #[test]
    fn manager_waits_for_a_question_but_releases_a_workflow_handoff() -> Result<()> {
        let ask = |outcome: &str, metadata: Value| {
            let report = json!({"operation_id":"ask","summary":"Which folder?", "outcome":outcome, "metadata":metadata});
            asks_for_reply(&json!({"report":report.to_string()}))
        };
        assert!(ask("needs_input", json!({}))?);
        assert!(!ask("needs_input", json!({"implementation_capsule":{}}))?);
        for status in ["plan_ready", "handoff_ready", "blocked"] {
            assert!(!ask(status, json!({}))?);
        }
        Ok(())
    }

    #[test]
    fn manager_accepts_only_new_text_in_the_bound_thread_and_turn() {
        let mut seen = BTreeMap::new();
        let id = uuid::Uuid::new_v4();
        let mut request = json!({"method":"turn/steer","params":{
            "threadId":"a","expectedTurnId":"one","clientUserMessageId":id,
            "input":[{"type":"text","text":"wait","text_elements":[]}],
            "model":"other","cwd":"/","permissions":"other","toolOutput":"other"
        }});
        assert!(text_params(&request, "b", Some("one"), "medium", &mut seen).is_none());
        assert!(text_params(&request, "a", Some("two"), "medium", &mut seen).is_none());
        assert!(text_params(&request, "a", None, "medium", &mut seen).is_none());
        assert_eq!(
            text_params(&request, "a", Some("one"), "medium", &mut seen),
            Some(
                json!({"threadId":"a","expectedTurnId":"one","clientUserMessageId":id,
                "input":[{"type":"text","text":"wait"}]})
            )
        );
        assert!(text_params(&request, "a", Some("one"), "medium", &mut seen).is_none());
        request["method"] = json!("turn/start");
        request["params"]["expectedTurnId"] = Value::Null;
        assert!(text_params(&request, "a", None, "medium", &mut seen).is_none());
        request["params"]["clientUserMessageId"] = json!(uuid::Uuid::new_v4());
        assert!(text_params(&request, "a", Some("one"), "medium", &mut seen).is_none());
        for input in [
            json!([]),
            json!([{"type":"localImage","text":"image"}]),
            json!([{"type":"text","text":" " }]),
            json!([{"type":"text","text":"hello"},{}]),
        ] {
            let mut invalid = request.clone();
            invalid["params"]["input"] = input;
            assert!(text_params(&invalid, "a", None, "medium", &mut seen).is_none());
        }
        let message = text_params(&request, "a", None, "medium", &mut seen).unwrap();
        assert_eq!(message["effort"], "medium");
        assert!(message.get("cwd").is_none());
        request["params"]["clientUserMessageId"] = json!(uuid::Uuid::new_v4());
        request["params"]["effort"] = json!("medium");
        assert!(text_params(&request, "a", None, "unknown", &mut seen).is_none());
        assert_eq!(
            text_params(&request, "a", None, "ultra", &mut seen).unwrap()["effort"],
            "ultra"
        );
        assert_eq!(visible_text("a\x1b\x07\r\n\tb"), "a\n\tb");
    }
}
