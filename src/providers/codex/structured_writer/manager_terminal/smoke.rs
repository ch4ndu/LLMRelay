use super::*;
use tokio::io::{duplex, split, BufReader};

// Run the test executable on a disposable PTY with --ignored --nocapture,
// HOME = CODEX_HOME = cwd under /private/tmp, and outbound network disabled.
// At the markers submit "steer" then "follow up". No app server or agent runs.
#[tokio::test]
#[ignore = "requires the installed Codex TUI, isolated home and a PTY driver"]
async fn native_manager_steer_and_follow_up() -> Result<()> {
    let home = std::env::current_dir()?;
    ensure!(
        home.parent() == Some(Path::new("/private/tmp"))
            && std::env::var_os("HOME").as_deref() == Some(home.as_os_str())
            && std::env::var_os("CODEX_HOME").as_deref() == Some(home.as_os_str())
            && !home.join("auth.json").try_exists()?,
        "Use an empty disposable home"
    );
    let (executable, version) = crate::providers::executable_and_version(Provider::Codex)?;
    let expected = std::env::var("AGENTPANE_CODEX_MANAGER_VERSION")
        .unwrap_or_else(|_| crate::providers::codex::CATALOG_BRIDGE_VERSION.into());
    ensure!(version == expected);
    let number = version
        .strip_prefix("codex-cli ")
        .context("Unexpected CLI version")?;
    let thread = uuid::Uuid::new_v4().to_string();
    let turn = uuid::Uuid::new_v4().to_string();
    let launch = json!({
        "thread": {"id":thread,"sessionId":thread,"cwd":home,"cliVersion":number,
            "createdAt":1,"updatedAt":1,"recencyAt":1},
        "cwd":home, "reasoningEffort":"high", "sandbox":{"type":"readOnly","networkAccess":false}
    });
    let init = json!({"userAgent":format!("agentpane/{number}"),"codexHome":home,
        "platformFamily":"unix","platformOs":"macos"});
    let mut terminal = ManagerTerminal::open(&executable, &version, &home, launch, init).await?;
    let (client, provider) = duplex(65536);
    let endpoint = |stream| {
        let (reader, input) = split(stream);
        Server {
            input,
            output: BufReader::new(reader),
        }
    };
    let mut server = endpoint(client);
    let mut peer = endpoint(provider);
    terminal.turn(&turn, true).await?;
    eprintln!("TASKDECK_SMOKE_STEER");
    let completed = json!({"method":"turn/completed","params":{
        "threadId":thread,"turn":{"id":turn,"status":"completed","items":[]}}});
    let respond = async {
        let steer = peer.frame().await?;
        assert_eq!(steer["method"], "turn/steer");
        assert_eq!(steer["params"]["threadId"], thread);
        assert_eq!(steer["params"]["expectedTurnId"], turn);
        assert_eq!(steer["params"]["input"][0]["text"], "steer");
        peer.send(&json!({"id":steer["id"],"result":{"turnId":turn}}))
            .await?;
        peer.send(&completed).await?;
        Ok(steer["params"]["clientUserMessageId"].clone())
    };
    let (received, client_id) =
        tokio::try_join!(terminal.next_frame(&mut server, &turn, true), respond)?;
    assert_eq!(received, completed);
    let typed = json!({"type":"userMessage","id":"typed","clientId":client_id,
        "content":[{"type":"text","text":"steer"}]});
    terminal
        .echo(
            "item/started",
            &turn,
            &json!({"startedAtMs":1,"item":typed}),
        )
        .await?;
    terminal
        .echo(
            "item/completed",
            &turn,
            &json!({"completedAtMs":2,"item":typed}),
        )
        .await?;
    let item = json!({"startedAtMs":3,"item":{"id":"reply","text":""}});
    terminal.assistant("item/started", &turn, &item).await?;
    let reply = json!({"itemId":"reply", "delta":"DECKREPLY"});
    terminal
        .assistant("item/agentMessage/delta", &turn, &reply)
        .await?;
    let done = json!({"completedAtMs":4,"item":{"id":"reply","text":"DECKREPLY"}});
    terminal.assistant("item/completed", &turn, &done).await?;
    terminal.turn(&turn, false).await?;
    let role = Role {
        effort: "high",
        channel: Channel::Worker(crate::domain::RoleKind::Manager),
        socket: home.join("role.sock"),
        credential: "fixture".into(),
        cwd: home.clone(),
        thread: thread.clone(),
    };
    let listener = UnixListener::bind(&role.socket)?;
    let notify = async {
        // A stale wake cannot generate a turn. The following current one can.
        for result in [Value::Null, json!("Explorer finished")] {
            for wait in [true, false] {
                let (stream, _) = listener.accept().await?;
                let mut client = BufReader::new(stream);
                let mut line = String::new();
                client.read_line(&mut line).await?;
                let request = RoleRequest::decode_frame(line.as_bytes())?;
                assert_eq!(request.credential, "fixture");
                assert!(matches!(
                    (wait, request.operation),
                    (true, RoleOperation::WaitForManagerNotice)
                        | (false, RoleOperation::ClaimManagerNotice)
                ));
                let body = if wait { &Value::Null } else { &result };
                let reply = json!({"ok":true,"result":body,"error":null});
                client
                    .get_mut()
                    .write_all(format!("{reply}\n").as_bytes())
                    .await?;
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    let (notice, ()) = tokio::try_join!(terminal.next_prompt(&mut server, &turn, &role), notify)?;
    assert_eq!(notice.params["threadId"], thread);
    assert_eq!(notice.params["input"][0]["text"], "Explorer finished");
    assert_eq!(notice.notice.as_deref(), Some("Explorer finished"));
    assert!(notice.terminal_id.is_none());
    eprintln!("TASKDECK_SMOKE_FOLLOW_UP");
    peer.send(&json!({"method":"thread/prediction/updated","params":{"threadId":thread,"sourceTurnId":turn}})).await?;
    let next = terminal.next_prompt(&mut server, &turn, &role).await?;
    assert!(next.terminal_id.is_some() && next.notice.is_none());
    assert_eq!(next.params["threadId"], thread);
    assert_eq!(next.params["input"][0]["text"], "follow up");
    terminal.close().await;
    Ok(())
}
