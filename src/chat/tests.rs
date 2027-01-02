use super::{
    launch, native, protection, protocol::*, recording, sessions, store, terminal::Screen,
};
use crate::{domain::PeerProcessIdentity, store::Store};
use anyhow::Result;
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::params;
use serde_json::{json, Value};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::Path;
use std::time::SystemTime;

pub(super) const BOOT: &str = "darwin:bootsessionuuid:10101010-1010-4010-8010-101010101010";

pub(super) fn insert_chat(db: &rusqlite::Connection, id: &str, folder: &str) -> Result<()> {
    db.execute(
        "INSERT INTO chats(id,epoch,title,folder,folder_key,boot,state,reason)
        VALUES(?1,?1,'Personal',?2,?1,?3,'open','Recording output.')",
        params![id, folder, BOOT],
    )?;
    Ok(())
}

#[test]
fn chat_text_requires_the_verified_version_for_each_executable() {
    let older = "4c40d6fb7cbac09dd86f1eeacf57c87f658b4a59d55a9c0c99fd9a43c5303a30";
    let newer = "3d2258f595959d3fc8034b80c91dde095774637dbaddc791b21f5013c35e1763";
    let v357 = b"2.1.357 (Claude Code)\n";
    let v358 = b"2.1.358 (Claude Code)\n";
    assert!(launch::matches_version(Some(older), v357));
    assert!(launch::matches_version(Some(newer), v358));
    assert!(!launch::matches_version(Some(older), v358));
    assert!(!launch::matches_version(Some(newer), v357));
    assert!(!launch::matches_version(None, v358));
    assert!(!launch::matches_version(Some(&"0".repeat(64)), v358));
    assert!(!launch::matches_version(
        Some(newer),
        b"2.1.359 (Claude Code)\n"
    ));
    assert!(!launch::matches_version(
        Some(newer),
        b"2.1.358 (Claude Code)\n\n"
    ));
}

#[test]
fn chat_selection_is_reviewed_and_survives_history_without_relabeling_older_chats() -> Result<()> {
    let store = Store::open(Path::new(":memory:"))?;
    let db = store.lock()?;
    let mut open = json!({"kind":"open","operation_id":uuid::Uuid::new_v4(),"expected_version":1,
        "title":"Personal","path":null,"project_id":null,"project_review":null,"allow_limited":true,"text_only":true});
    let Command::Open { profile, .. } = serde_json::from_value(open.clone())? else {
        unreachable!()
    };
    assert_eq!(profile, Profile::default());
    insert_chat(&db, "old", "/old")?;
    for (i, selected) in Profile::choices().iter().enumerate() {
        open["profile"] = json!(selected);
        assert!(super::valid_command(&open));
        let id = format!("chat-{i}");
        let folder = format!("/{id}");
        insert_chat(&db, &id, &folder)?;
        db.execute("INSERT INTO operation_receipts VALUES(?1,'desktop_chat','chat_command','hash',?2,'now')",
            params![id, json!({"entity_id":id,"state":"opening","entity_kind":"chat",
                "detail":{"profile":selected}}).to_string()])?;
    }
    db.execute("UPDATE chats SET state='closed'", [])?;
    let view = store::projection(&db, Some(Ok(())))?;
    assert_eq!(view["profiles"], json!(Profile::choices()));
    let rows = view["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    for (i, selected) in Profile::choices().iter().enumerate() {
        assert_eq!(rows[2 - i]["profile"], json!(selected));
    }
    assert_eq!(rows[3]["profile"], json!(Profile::default()));
    for unsupported in [
        Value::Null,
        json!({"model":"claude-opus-5-5","effort":"medium"}),
        json!({"model":"claude-opus-5-6","effort":"low"}),
        json!({"model":"other","effort":"high"}),
        json!({"model":"claude-opus-5-6","effort":"high","tools":true}),
    ] {
        open["profile"] = unsupported;
        assert!(!super::valid_command(&open));
    }
    Ok(())
}

#[test]
fn chat_stream_requires_the_reviewed_model_and_rejects_a_conflicting_effort() -> Result<()> {
    let sid = uuid::Uuid::new_v4();
    let start = |profile: Profile| -> Result<Conversation> {
        let (mut stream, request) = Conversation::new(sid, profile);
        let init: Value = serde_json::from_str(&request)?;
        let bound = json!({"type":"system","subtype":"ui_invalidate","session_id":sid});
        let control = json!({"type":"control_response","response":{"request_id":init["request_id"],"subtype":"success"}});
        stream.receive(format!("{bound}\n{control}\n").as_bytes())?;
        let (_reader, writer) = test_pipe()?;
        let _pending = stream.begin(&STANDARD.encode("hello"))?;
        stream.commit(&writer)?;
        Ok(stream)
    };
    for selected in Profile::choices() {
        let init = json!({"type":"system","subtype":"init","session_id":sid,"model":selected.model,
            "effort":{"level":selected.effort},"tools":[],"mcp_servers":[]});
        let reply = json!({"type":"assistant","session_id":sid,"message":{"role":"assistant","model":selected.model,
            "effort":selected.effort,"content":[{"type":"text","text":"hello"}]}});
        let mut stream = start(selected.clone())?;
        stream.receive(format!("{init}\n{reply}\n").as_bytes())?;
        assert!(!stream.stopped());
        let other = if selected.effort == "medium" {
            "high"
        } else {
            "medium"
        };
        let mut wrong = init.clone();
        wrong["effort"] = other.into();
        assert!(start(selected.clone())?
            .receive(format!("{wrong}\n").as_bytes())
            .is_err());
        for (field, value) in [("effort", other), ("model", "other")] {
            let mut wrong = reply.clone();
            wrong["message"][field] = value.into();
            assert!(start(selected.clone())?
                .receive(format!("{init}\n{wrong}\n").as_bytes())
                .is_err());
        }
    }
    Ok(())
}

#[test]
fn chat_open_requires_the_review_and_text_consent_in_the_journal() {
    let mut body = json!({"kind":"open","operation_id":uuid::Uuid::new_v4(),"expected_version":1,
        "title":"Personal","path":null,"project_id":null,"allow_limited":true});
    assert!(!super::valid_command(&body));
    body["text_only"] = true.into();
    assert!(!super::valid_command(&body));
    body["project_review"] = serde_json::Value::Null;
    assert!(super::valid_command(&body));
    body["allow_limited"] = false.into();
    assert!(!super::valid_command(&body));
    body["allow_limited"] = true.into();
    body["text_only"] = false.into();
    assert!(!super::valid_command(&body));
    body.as_object_mut().unwrap().remove("text_only");
    body["keyboard_requested"] = false.into();
    assert!(!super::valid_command(&body));
    body["keyboard_requested"] = true.into();
    assert!(!super::valid_command(&body));
    body.as_object_mut().unwrap().remove("keyboard_requested");
    body["text_only"] = true.into();
    body["project_id"] = "p".into();
    assert!(!super::valid_command(&body));
    body["project_review"] = json!({"version":1,"repository_path":"/project",
        "repository_identity":"repo","display_name":"Project"});
    assert!(super::valid_command(&body));
    body["path"] = "/different".into();
    assert!(!super::valid_command(&body));
}

#[test]
fn chat_title_checks_unicode_scalars_and_utf8_bytes() {
    assert!(protection::validate_title(&"é".repeat(200)).is_ok());
    assert!(protection::validate_title(&"a".repeat(201)).is_err());
    assert!(protection::validate_title(&"🦀".repeat(128)).is_ok());
    assert!(protection::validate_title(&"🦀".repeat(129)).is_err());
    assert!(protection::validate_title("\u{2003}").is_err());
    assert!(protection::validate_title("two\nlines").is_err());
}

#[test]
fn chat_recording_rotates_and_marks_paused_output_without_losing_live_bytes() -> Result<()> {
    let store = Store::open(Path::new(":memory:"))?;
    let mut db = store.lock()?;
    let tx = db.transaction()?;
    insert_chat(&tx, "a", "/a")?;
    tx.execute("UPDATE chats SET keyboard_requested=1 WHERE id='a'", [])?;
    tx.execute(
        "UPDATE chat_settings SET per_chat_bytes=?1,total_bytes=?2",
        params![MIB, 2 * MIB],
    )?;
    let frame = vec![b'X'; recording::FRAME];
    for n in 0..17 {
        recording::append(&tx, "a", n * recording::FRAME as i64, &frame)?;
    }
    let mut request = Read {
        chat_id: "a".into(),
        epoch: "a".into(),
        cursor: 0,
        mode: Mode::Recording,
    };
    let end = 17 * recording::FRAME as i64;
    let first = recording::saved(&tx, &request, end)?;
    assert_eq!(first.as_object().unwrap().len(), 7);
    assert!(first.get("turn_pending").is_none());
    assert_eq!(first["gap"], true);
    assert_eq!(first["next"], 2 * recording::FRAME);
    assert_eq!(recording::usage(&tx)?, MIB);
    // One shared byte remains, but rotating a local frame makes room for the entire write.
    insert_chat(&tx, "b", "/b")?;
    for n in 0..16 {
        let len = if n == 15 {
            recording::FRAME - 1
        } else {
            recording::FRAME
        };
        recording::append(&tx, "b", n * recording::FRAME as i64, &frame[..len])?;
    }
    assert_eq!(recording::usage(&tx)?, 2 * MIB - 1);
    recording::append(&tx, "a", end, b"next")?;
    let end = end + 4;
    let state = store::projection(&tx, Some(Ok(())))?;
    assert_eq!(state["available"], true);
    assert_eq!(state["reason"], protection::WARNING);
    assert_eq!(state["full"], false);
    assert_eq!(state["rows"][0]["paused"], false);
    assert_eq!(state["rows"][0]["keyboard_available"], false);
    let row = &state["rows"][1];
    assert_eq!(row["id"], "a");
    assert_eq!(row["keyboard_available"], true);
    assert!(row["keyboard_reason"].as_str().unwrap().contains("Review"));
    assert_eq!(row["used_bytes"], MIB - recording::FRAME as i64 + 4);
    assert_eq!(row["dropped_bytes"], 2 * recording::FRAME);
    assert!(row["reason"].as_str().unwrap().contains("missing"));
    let action = |version| Target {
        operation_id: uuid::Uuid::new_v4().to_string(),
        chat_id: "a".into(),
        epoch: "a".into(),
        expected_version: version,
    };
    let pause = Command::Pause(action(1));
    let Command::Pause(target) = &pause else {
        unreachable!()
    };
    assert_eq!(store::update(&tx, &pause, target)?, "paused");
    assert!(store::update(&tx, &pause, target).is_err());
    let mut screen = Screen::default();
    screen.output(b"live");
    recording::append(&tx, "a", end, b"live")?;
    request.mode = Mode::Live;
    assert_eq!(screen.live(&request)?["data"], "bGl2ZQ==");
    let resume = Command::Resume(action(2));
    let Command::Resume(target) = &resume else {
        unreachable!()
    };
    assert_eq!(store::update(&tx, &resume, target)?, "recording");
    recording::append(&tx, "a", end + 4, b"ok")?;
    request.mode = Mode::Recording;
    request.cursor = end;
    let next = recording::saved(&tx, &request, end + 6)?;
    assert_eq!(next["gap"], true);
    assert_eq!(next["data"], "b2s=");
    assert_eq!(store::projection(&tx, Some(Ok(())))?["rows"][1]["gaps"], 1);
    assert_eq!(store::projection(&tx, None)?["rows"], json!([]));

    // The last shared byte cannot hold half of a two-byte scalar.
    insert_chat(&tx, "c", "/c")?;
    let remaining = 2 * MIB - recording::usage(&tx)?;
    assert!((1..=recording::FRAME as i64).contains(&remaining));
    let text = format!("{}Ý", "x".repeat(remaining as usize - 1));
    recording::append_text(&tx, "c", 0, &text)?;
    let state = store::projection(&tx, Some(Ok(())))?;
    let capped = &state["rows"][0];
    assert_eq!(capped["used_bytes"], remaining - 1);
    assert_eq!(capped["dropped_bytes"], 2);
    assert_eq!(capped["gaps"], 1);
    assert_eq!(capped["paused"], true);
    Ok(())
}

#[test]
fn chat_recording_rotation_preserves_utf8_after_gaps() -> Result<()> {
    let store = Store::open(Path::new(":memory:"))?;
    let mut db = store.lock()?;
    let tx = db.transaction()?;
    insert_chat(&tx, "a", "/a")?;
    tx.execute(
        "UPDATE chat_settings SET per_chat_bytes=?1,total_bytes=?2",
        params![MIB, 2 * MIB],
    )?;
    let mut screen = Screen::default();
    let mut read = Read {
        chat_id: "a".into(),
        epoch: "a".into(),
        mode: Mode::Live,
        cursor: 0,
    };
    let suffix = "reply\r\nReady to send.\r\n";
    // Ý is C3 9D. A decoder starting at 9D can enter a terminal control string.
    let text = format!("{}Ý{suffix}", "x".repeat(recording::FRAME - 1));
    screen.output(text.as_bytes());
    let first = screen.live(&read)?;
    read.cursor = first["next"].as_i64().unwrap();
    let second = screen.live(&read)?;
    assert_eq!(second["gap"], false);
    let mut continuous = STANDARD.decode(first["data"].as_str().unwrap())?;
    continuous.extend(STANDARD.decode(second["data"].as_str().unwrap())?);
    assert_eq!(continuous, text.as_bytes());

    recording::append_text(&tx, "a", 0, &text)?;
    let mut end = text.len() as i64;
    let frame = "x".repeat(recording::FRAME);
    for _ in 0..15 {
        screen.output(frame.as_bytes());
        recording::append_text(&tx, "a", end, &frame)?;
        end += frame.len() as i64;
    }
    read.cursor = 0;
    read.mode = Mode::Recording;
    let saved = recording::saved(&tx, &read, end)?;
    assert_eq!(saved["gap"], true);
    assert_eq!(saved["data"], STANDARD.encode(format!("Ý{suffix}")));
    assert_eq!(saved["next"], text.len());
    assert_eq!(recording::usage(&tx)?, end - (recording::FRAME - 1) as i64);

    screen.output(&frame.as_bytes()[..recording::FRAME - suffix.len() - 1]);
    read.mode = Mode::Live;
    let resumed = screen.live(&read)?;
    assert_eq!(resumed["gap"], true);
    let data = STANDARD.decode(resumed["data"].as_str().unwrap())?;
    assert!(data.starts_with(suffix.as_bytes()));
    assert_eq!(resumed["next"], recording::FRAME + 1 + data.len());
    Ok(())
}

#[test]
fn chat_limits_bind_exact_loss_and_keep_each_recording() -> Result<()> {
    let store = Store::open(Path::new(":memory:"))?;
    let mut db = store.lock()?;
    let tx = db.transaction()?;
    let frame = vec![1; recording::FRAME];
    for id in ["a", "b"] {
        insert_chat(&tx, id, id)?;
        for n in 0..20 {
            recording::append(&tx, id, n * recording::FRAME as i64, &frame)?;
        }
    }
    let limits = Limits {
        expected_version: 1,
        open_limit: 2,
        per_chat_bytes: MIB,
        total_bytes: MIB,
    };
    let preview = recording::limits(&tx, &limits, None)?;
    assert_eq!(preview["removed_bytes"], 24 * recording::FRAME);
    assert!(recording::limits(&tx, &limits, Some(None)).is_err());
    let end = 20 * recording::FRAME as i64;
    recording::append(&tx, "b", end, &frame)?;
    assert!(recording::limits(&tx, &limits, Some(preview["trim_key"].as_str())).is_err());
    assert_eq!(recording::usage(&tx)?, 41 * recording::FRAME as i64);
    tx.execute("UPDATE chats SET paused=1 WHERE id='b'", [])?;
    let prior = recording::limits(&tx, &limits, None)?;
    tx.execute(
        "UPDATE chat_output SET bytes=zeroblob(length(bytes)) WHERE chat_id='b' AND offset=0",
        [],
    )?;
    assert!(recording::limits(&tx, &limits, Some(prior["trim_key"].as_str())).is_err());
    let exact = recording::limits(&tx, &limits, None)?;
    recording::append(&tx, "b", end + recording::FRAME as i64, b"omitted suffix")?;
    assert_eq!(
        recording::limits(&tx, &limits, None)?["trim_key"],
        exact["trim_key"]
    );
    assert_eq!(
        exact["loss"],
        json!([
            {"chat_id":"a","bytes":19 * recording::FRAME},
            {"chat_id":"b","bytes":6 * recording::FRAME}
        ])
    );
    recording::limits(&tx, &limits, Some(exact["trim_key"].as_str()))?;
    assert_eq!(recording::usage(&tx)?, MIB);
    recording::append(&tx, "a", end, b"omitted")?;
    let state = store::projection(&tx, Some(Ok(())))?;
    assert_eq!(state["full"], true);
    assert_eq!(state["rows"][1]["paused"], true);
    assert_eq!(state["rows"][1]["gaps"], 1);
    assert!(state["rows"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["used_bytes"].as_i64().unwrap() > 0));
    Ok(())
}

#[test]
fn chat_terminal_takeover_refuses_old_peer_binding_and_replay() -> Result<()> {
    let mut screen = Screen::default();
    screen.observe(SystemTime::now());
    let peer = PeerProcessIdentity {
        pid: 42,
        native_start_marker: "first".into(),
    };
    let changed = PeerProcessIdentity {
        pid: 42,
        native_start_marker: "later".into(),
    };
    let mut request = Terminal {
        kind: Action::Attach,
        chat_id: "a".into(),
        epoch: "epoch".into(),
        binding: uuid::Uuid::new_v4().to_string(),
        sequence: 0,
        expected_attachment_revision: Some(0),
        expected_output: Some(0),
        expected_job: None,
        data: None,
        rows: None,
        columns: None,
    };
    let read = Read {
        chat_id: "a".into(),
        epoch: "epoch".into(),
        mode: Mode::Live,
        cursor: 0,
    };
    screen.present(&peer, &read)?;
    assert!(screen.attach(&peer, &request, 0).is_err());
    screen.output(b"initial");
    request.expected_output = Some(7);
    assert!(screen.attach(&peer, &request, 0).is_err());
    screen.present(&peer, &read)?;
    screen.attach(&peer, &request, 0)?;
    let old = request.binding.clone();
    request.binding = uuid::Uuid::new_v4().to_string();
    screen.present(&changed, &read)?;
    assert!(screen.attach(&changed, &request, 1).is_err());
    request.expected_attachment_revision = Some(1);
    screen.attach(&changed, &request, 1)?;
    request.kind = Action::Message;
    request.sequence = 1;
    request.expected_attachment_revision = None;
    assert!(screen.advance(&peer, &request, 2).is_err());
    let fresh = std::mem::replace(&mut request.binding, old);
    assert!(screen.advance(&changed, &request, 2).is_err());
    request.binding = fresh;
    screen.advance(&changed, &request, 2)?;
    assert!(screen.advance(&changed, &request, 2).is_err());
    request.sequence = 2;
    assert!(screen.advance(&changed, &request, 2).is_err());
    request.kind = Action::Attach;
    request.binding = uuid::Uuid::new_v4().to_string();
    request.sequence = 0;
    request.expected_attachment_revision = Some(2);
    screen.attach(&changed, &request, 2)?;
    screen.output(b"another prompt");
    request.kind = Action::Message;
    request.sequence = 1;
    request.expected_attachment_revision = None;
    assert!(screen.advance(&changed, &request, 3).is_err());
    request.expected_output = Some(21);
    assert!(screen.advance(&changed, &request, 3).is_err());
    screen.present(&changed, &read)?;
    request.kind = Action::Attach;
    request.binding = uuid::Uuid::new_v4().to_string();
    request.sequence = 0;
    request.expected_attachment_revision = Some(3);
    screen.attach(&changed, &request, 3)?;
    request.kind = Action::Resize;
    request.sequence = 1;
    request.expected_attachment_revision = None;
    request.expected_output = None;
    screen.advance(&changed, &request, 4)?;
    request.kind = Action::Message;
    request.sequence = 2;
    request.expected_output = Some(21);
    screen.advance(&changed, &request, 4)?;
    assert!(screen.advance(&changed, &request, 4).is_err());
    Ok(())
}

pub(super) fn test_pipe() -> std::io::Result<(File, File)> {
    let mut fds = [-1; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // A successful pipe transfers two fresh descriptors in read, write order.
    let reader = unsafe { File::from_raw_fd(fds[0]) };
    let writer = unsafe { File::from_raw_fd(fds[1]) };
    for fd in [reader.as_raw_fd(), writer.as_raw_fd()] {
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok((reader, writer))
}

pub(super) fn ready_screen() -> Result<Screen> {
    let sid = uuid::Uuid::new_v4();
    let (conversation, request) = Conversation::new(sid, Default::default());
    let init: Value = serde_json::from_str(&request)?;
    let control = json!({"type":"control_response","response":{
        "request_id":init["request_id"],"subtype":"success","response":{}}});
    let bound = json!({"type":"system","subtype":"ui_invalidate","session_id":sid});
    let mut screen = Screen::default();
    screen.conversation = conversation;
    screen.receive(format!("{control}\n{bound}\n").as_bytes())?;
    assert!(screen.conversation.ready());
    Ok(screen)
}

pub(super) fn assert_incomplete_message(
    screen: &mut Screen,
    interrupt: impl FnOnce() -> Result<()>,
) -> Result<()> {
    use std::io::Read as _;

    let peer = PeerProcessIdentity::new(42, "peer".into()).unwrap();
    let review: Read = serde_json::from_value(json!({
        "chat_id":"c","epoch":"c","mode":"live","cursor":0
    }))?;
    let end = screen.present(&peer, &review)?["next"].clone();
    let binding = uuid::Uuid::new_v4();
    let attach = Terminal::parse(json!({"kind":"attach","chat_id":"c","epoch":"c",
        "binding":binding,"sequence":0,"expected_attachment_revision":0,"expected_output":end}))?;
    screen.attach(&peer, &attach, 0)?;
    let send = Terminal::parse(json!({"kind":"message","chat_id":"c","epoch":"c",
        "binding":binding,"sequence":1,"expected_output":end,"data":STANDARD.encode("message")}))?;
    let body = screen.message(&peer, &send, 1)?;
    let (mut reader, writer) = test_pipe()?;
    launch::write_body(&writer, &body)?;
    interrupt()?;
    assert!(screen.commit(&peer, &send, 1, &writer).is_err());
    assert!(screen.conversation.stopped());
    drop(writer);
    let mut written = Vec::new();
    reader.read_to_end(&mut written)?;
    assert_eq!(written, body);
    Ok(())
}

#[test]
fn chat_text_send_survives_resize_but_never_replays_an_unconfirmed_turn() -> Result<()> {
    use std::io::Read as _;

    let sid = uuid::Uuid::new_v4();
    let (mut stream, request) = Conversation::new(sid, Default::default());
    let init: Value = serde_json::from_str(&request)?;
    assert_eq!(init["type"], "control_request");
    assert_eq!(init["request"], json!({"subtype":"initialize"}));
    let line = |event: Value| format!("{event}\n");
    let control = line(json!({"type":"control_response","response":{
        "request_id":init["request_id"],"subtype":"success","response":{"padding":"x".repeat(80_000)}}}));
    for part in control.as_bytes().chunks(recording::FRAME) {
        assert!(stream.receive(part)?.is_none());
    }
    assert!(!stream.ready());
    assert!(stream.turn_pending());
    let bound = line(json!({"type":"system","subtype":"ui_invalidate","session_id":sid}));
    let ready = stream.receive(bound.as_bytes())?.unwrap();
    assert_eq!(ready, "Ready to send.\r\n");
    for invalid in ["", " \t", "\n /help", "\0", "\u{1b}[200~paste", "x\u{9b}"] {
        assert!(stream.begin(&STANDARD.encode(invalid)).is_err());
    }
    assert!(stream.begin("not base64").is_err());
    assert!(stream.begin(&STANDARD.encode([0xff])).is_err());
    assert!(stream.begin(&STANDARD.encode(vec![b'x'; 16_385])).is_err());
    let mut screen = Screen::default();
    screen.conversation = stream;
    screen.observe(SystemTime::now());
    screen.output(ready.as_bytes());
    let peer = PeerProcessIdentity {
        pid: 42,
        native_start_marker: "native".into(),
    };
    let mut read = Read {
        chat_id: "c".into(),
        epoch: "e".into(),
        mode: Mode::Live,
        cursor: 0,
    };
    let initial = screen.present(&peer, &read)?;
    assert_eq!(initial.as_object().unwrap().len(), 8);
    assert_eq!(initial["turn_pending"], false);
    let end = initial["next"].as_i64().unwrap();
    let attach = |revision: i64, output: i64| {
        Terminal::parse(json!({"kind":"attach","chat_id":"c","epoch":"e",
        "binding":uuid::Uuid::new_v4(),"sequence":0,"expected_attachment_revision":revision,"expected_output":output}))
    };
    let first = attach(0, end)?;
    screen.attach(&peer, &first, 0)?;
    let resize = Terminal::parse(json!({"kind":"resize","chat_id":"c","epoch":"e",
        "binding":first.binding,"sequence":1,"columns":112,"rows":34}))?;
    screen.advance(&peer, &resize, 1)?;
    let text = "🦀".to_owned() + &"\"".repeat(16_380);
    let mut action = json!({"kind":"input","chat_id":"c","epoch":"e","binding":first.binding,
        "sequence":2,"expected_output":end,"data":STANDARD.encode(&text)});
    assert!(Terminal::parse(action.clone()).is_err());
    action["kind"] = "message".into();
    let mut send = Terminal::parse(action)?;
    let status = line(json!({"type":"auth_status","session_id":sid}));
    let (part, rest) = status.as_bytes().split_at(status.len() / 2);
    assert!(screen.receive(part)?.is_none());
    assert_eq!(screen.present(&peer, &read)?, initial);
    assert!(!screen.conversation.ready());
    assert!(screen.message(&peer, &send, 1).is_err());
    assert!(screen.receive(rest)?.is_none());
    assert_eq!(screen.present(&peer, &read)?, initial);
    assert!(screen.conversation.ready());
    let bytes = screen.message(&peer, &send, 1)?;
    assert_eq!(screen.live(&read)?["turn_pending"], true);
    assert!(screen.message(&peer, &send, 1).is_err());
    assert!(serde_json::from_slice::<Value>(&bytes).is_err());
    let (mut reader, writer) = test_pipe()?;
    launch::nonblocking(&writer)?;
    let capture = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut data = String::new();
        reader.read_to_string(&mut data).unwrap();
        (reader, data)
    });
    launch::write_body(&writer, &bytes)?;
    screen.commit(&peer, &send, 1, &writer)?;
    drop(writer);
    read.cursor = end;
    let waiting = screen.present(&peer, &read)?;
    assert_eq!(waiting["data"], "");
    assert_eq!(waiting["next"], end);
    assert_eq!(waiting["turn_pending"], true);
    assert!(screen.message(&peer, &send, 1).is_err());
    let (reader, data) = capture.join().unwrap();
    assert_eq!(data.lines().count(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(&data)?,
        json!({"type":"user","session_id":sid,
        "message":{"role":"user","content":text},"parent_tool_use_id":null})
    );

    screen.invalidate();
    let peer = PeerProcessIdentity {
        pid: 43,
        native_start_marker: "reconnected".into(),
    };
    read.cursor = 0;
    let resumed = screen.present(&peer, &read)?;
    assert_eq!(resumed["next"], end);
    assert_eq!(resumed["data"], initial["data"]);
    assert_eq!(resumed["turn_pending"], true);
    let next = attach(1, end)?;
    screen.attach(&peer, &next, 1)?;
    send.binding = next.binding;
    send.sequence = 1;
    assert!(screen.message(&peer, &send, 2).is_err());
    let turn = json!({"type":"system","subtype":"init","session_id":sid,"model":protection::MODEL,
        "tools":[],"mcp_servers":[],"account":"first"});
    for event in [
        turn.clone(),
        json!({"type":"auth_status","session_id":sid,"account":"changed"}),
        json!({"type":"assistant","session_id":sid,"message":{"role":"assistant","content":[
            {"type":"thinking","thinking":"private"},{"type":"text","text":"One\n\u{1b}[2J\n\u{9b}A\n🦀"}]}}),
        json!({"type":"rate_limit_event","session_id":sid}),
    ] {
        assert!(screen.receive(line(event).as_bytes())?.is_none());
        assert_eq!(screen.live(&read)?["turn_pending"], true);
    }
    let result = line(json!({"type":"result","subtype":"success","session_id":sid,
        "is_error":false,"result":"duplicate"}));
    let reply = screen.receive(result.as_bytes())?.unwrap();
    assert_eq!(reply, "One\r\n[Line with terminal controls omitted]\r\n[Line with terminal controls omitted]\r\n🦀\r\nReady to send.\r\n");
    read.cursor = end;
    let completed = screen.present(&peer, &read)?;
    assert_eq!(completed["turn_pending"], false);
    assert_eq!(completed["data"], STANDARD.encode(&reply));
    let latest = completed["next"].as_i64().unwrap();
    assert_eq!(latest, end + reply.len() as i64);
    send.expected_output = Some(latest);
    send.data = Some(STANDARD.encode("Next"));
    let (_sink, next_writer) = test_pipe()?;
    launch::nonblocking(&next_writer)?;
    launch::write_body(&next_writer, &screen.message(&peer, &send, 2)?)?;
    screen.commit(&peer, &send, 2, &next_writer)?;
    assert_eq!(screen.live(&read)?["turn_pending"], true);
    assert!(screen.message(&peer, &send, 2).is_err());
    let assistant = json!({"type":"assistant","session_id":sid,
        "message":{"role":"assistant","content":[{"type":"text","text":"Two"}]}});
    let second = screen
        .receive(format!("{turn}\n{assistant}\n{result}").as_bytes())?
        .unwrap();
    assert_eq!(second, "Two\r\nReady to send.\r\n");
    read.cursor = latest;
    let completed = screen.present(&peer, &read)?;
    assert_eq!(completed["turn_pending"], false);
    assert_eq!(completed["data"], STANDARD.encode(&second));
    let reviewed_end = completed["next"].as_i64().unwrap();
    assert_eq!(reviewed_end, latest + second.len() as i64);
    send.sequence = 2;
    assert!(screen.message(&peer, &send, 2).is_err());
    let reviewed = attach(2, reviewed_end)?;
    screen.attach(&peer, &reviewed, 2)?;
    send.binding = reviewed.binding;
    send.sequence = 1;
    send.expected_output = Some(reviewed_end);
    let _pending = screen.message(&peer, &send, 3)?;
    // A read-only descriptor cannot acknowledge the final write.
    assert!(screen.commit(&peer, &send, 3, &reader).is_err());
    assert!(screen.conversation.stopped());
    assert_eq!(screen.live(&read)?["turn_pending"], true);
    assert!(screen.message(&peer, &send, 3).is_err());
    Ok(())
}

#[test]
fn chat_text_rejects_unbound_frames_tools_and_invalid_messages() -> Result<()> {
    let sid = uuid::Uuid::new_v4();
    let bound = format!(
        "{}\n",
        json!({"type":"system","subtype":"ui_invalidate","session_id":sid})
    );
    let (mut wrong, _) = Conversation::new(sid, Default::default());
    assert!(wrong.receive(bound.as_bytes())?.is_none());
    assert!(wrong.receive(b"{\"type\":\"control_response\",\"response\":{\"request_id\":\"other\",\"subtype\":\"success\"}}\n").is_err());
    assert!(wrong.stopped());
    let (mut malformed, _) = Conversation::new(sid, Default::default());
    assert!(malformed.receive(b"{")?.is_none());
    assert!(malformed.receive(b"\n").is_err());
    assert!(malformed.stopped());
    let (_reader, writer) = test_pipe()?;
    for event in [
        json!({"type":"system","subtype":"init","session_id":"other","model":protection::MODEL,"tools":[],"mcp_servers":[]}),
        json!({"type":"system","subtype":"init","session_id":sid,"model":"other","tools":[],"mcp_servers":[]}),
        json!({"type":"system","subtype":"init","session_id":sid,"model":protection::MODEL,"tools":["shell"],"mcp_servers":[]}),
        json!({"type":"system","subtype":"init","session_id":sid,"model":protection::MODEL,"tools":[],"mcp_servers":["tool"]}),
        json!({"type":"control_request","session_id":sid}),
        json!({"type":"result","session_id":sid,"subtype":"success","is_error":false}),
        json!({"type":"auth_status","session_id":"other"}),
    ] {
        let (mut stream, request) = Conversation::new(sid, Default::default());
        let init: Value = serde_json::from_str(&request)?;
        let control = json!({"type":"control_response","response":{"request_id":init["request_id"],"subtype":"success"}});
        assert_eq!(
            stream
                .receive(format!("{bound}{control}\n").as_bytes())?
                .as_deref(),
            Some("Ready to send.\r\n")
        );
        let _pending = stream.begin(&STANDARD.encode("plain\ntext"))?;
        stream.commit(&writer)?;
        assert!(stream.receive(format!("{event}\n").as_bytes()).is_err());
        assert!(stream.stopped());
    }
    Ok(())
}

#[test]
fn chat_project_revision_is_exact_until_open_and_identity_stays_bound() -> Result<()> {
    use crate::server::web_operation_tests::{server_test_application, server_test_repository};
    use crate::workspace::branch;

    let (root, app, _, _) = server_test_application();
    let repo = server_test_repository(&root.canonicalize()?, 1);
    let store = app.store.clone();
    let db = store.lock()?;
    let original = std::env::temp_dir()
        .canonicalize()?
        .join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&original)?;
    let moved = original.with_extension("moved");
    let folder = original.to_str().unwrap();
    let mut review = ProjectReview {
        version: 1,
        repository_path: folder.into(),
        repository_identity: format!("git:{folder}/.git"),
        display_name: "Project".into(),
    };
    db.execute(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
         VALUES('p','Project',?1,?2,'base','now','now')",
        params![folder, review.repository_identity],
    )?;
    db.execute(
        "INSERT INTO chats(id,epoch,title,folder,folder_key,boot,state,reason,project_id,repository_identity,keyboard_requested)
         SELECT 'c','e',display_name,repository_path,?1,'boot','opening','Checking',id,repository_identity,1
         FROM projects WHERE id='p'",
        [protection::folder_key(&original)?],
    )?;
    review.require_current(&db, "p")?;
    review.require_project(&db, "p", Some("c"))?;
    db.execute(
        "UPDATE projects SET queue_paused=1-queue_paused,version=version+1 WHERE id='p'",
        [],
    )?;
    assert!(review.require_current(&db, "p").is_err());
    assert!(review.require_project(&db, "p", Some("c")).is_err());
    review.version = 2;
    review.require_current(&db, "p")?;
    db.execute("UPDATE chats SET state='open' WHERE id='c'", [])?;
    review.require_project(&db, "p", Some("c"))?;
    db.execute(
        "UPDATE projects SET queue_paused=1-queue_paused,version=version+1 WHERE id='p'",
        [],
    )?;
    assert!(review.require_current(&db, "p").is_err());
    review.require_project(&db, "p", Some("c"))?;
    assert!(review.require_project(&db, "p", Some("other")).is_err());
    db.execute(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,queue_paused,created_at,updated_at)
         VALUES('b','Other',?1,?2,?3,0,'now','now')",
        params![repo.root.to_str(), repo.identity, repo.head],
    )?;
    branch::register(&db, "b", branch::registration_input(&repo)?)?;
    db.execute(
        "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
         VALUES('waiting','b','Ready in B','ready','now','now')",
        [],
    )?;
    drop(db);
    let scheduler = &app.scheduler;
    let checks = &scheduler.folders;
    let held = || -> Result<()> {
        let outcome = scheduler.claim_next_with_decision()?;
        assert!(outcome.plan.is_none());
        let decision = outcome.decision.unwrap();
        assert_eq!(decision.reason_code, "scheduler.chat_folder_unverified");
        assert_eq!(decision.subject.task_id.as_deref(), Some("waiting"));
        assert!(store.lock()?.query_row(
            "SELECT version=1 AND attention='none' AND lifecycle='ready'
             AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id='waiting') FROM tasks WHERE id='waiting'",
            [], |row| row.get::<_, bool>(0)
        )?);
        Ok(())
    };
    assert!(checks.holds(&store)?.is_empty());
    std::fs::rename(&original, &moved)?;
    assert_eq!(checks.holds(&store)?[0].id, "c");
    held()?;
    let (ready, release) = checks.pause_next("c");
    let desktop = || crate::server::desktop::desktop_state(&app, Ok(()));
    let snapshot = std::thread::scope(|scope| -> Result<_> {
        // The scan can time out while its worker is still paused.
        let release_reader = checks.pause_next_verified_after_scan();
        let response = scope.spawn(desktop);
        ready.recv_timeout(std::time::Duration::from_secs(5))?;
        let write = store.admission_connection().and_then(|db| {
            db.execute_batch(
                "BEGIN IMMEDIATE;
                 INSERT INTO task_comments(id,task_id,body,actor_kind,created_at)
                   VALUES('during-scan','task','Independent change','human','now');
                 INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,created_at)
                   SELECT 'pending','attempt',id,'Still queued','queued','now'
                   FROM role_generations WHERE attempt_id='attempt' AND role='manager';
                 COMMIT;",
            )?;
            Ok(())
        });
        release.send(())?;
        write?;
        release_reader.send(())?;
        response.join().unwrap()
    })?;
    let row = &snapshot["chat"]["rows"][0];
    assert_eq!(row["id"], "c");
    assert_eq!(row["project_id"], "p");
    assert_eq!(row["folder_unverified"], true);
    assert_eq!(snapshot["guidance_counts"]["attempt"]["active"], 1);
    assert_eq!(snapshot["guidance"][0]["id"], "pending");
    // A registered independent checkout is safe to list. A legacy project
    // still has to prove that it does not own the missing Chat folder.
    let branches = |id: &str| -> Result<Value> {
        branch::list(&store, serde_json::from_value(json!({"project_id": id}))?)
    };
    assert_eq!(branches("b")?["branches"], json!(["main"]));
    assert!(branches("p").is_err());
    std::os::unix::fs::symlink(&moved, &original)?;
    held()?;
    std::fs::remove_file(&original)?;
    std::fs::create_dir(&original)?;
    assert_eq!(desktop()?["chat"]["rows"][0]["folder_unverified"], true);
    assert_eq!(checks.holds(&store)?[0].id, "c");
    held()?;
    std::fs::remove_dir(&original)?;
    std::fs::rename(&moved, &original)?;
    assert!(checks.holds(&store)?.is_empty());
    assert_eq!(desktop()?["chat"]["rows"][0]["folder_unverified"], false);
    let verified = checks.verified(&store)?;
    store
        .lock()?
        .execute("UPDATE chats SET version=version+1 WHERE id='c'", [])?;
    let stale = super::desktop_projection(&*store.lock()?, Ok(()), &verified)?;
    assert_eq!(stale["rows"][0]["folder_unverified"], true);
    for state in ["closing", "held"] {
        store
            .lock()?
            .execute("UPDATE chats SET state=?1 WHERE id='c'", [state])?;
        held()?;
    }
    store
        .lock()?
        .execute("UPDATE chats SET state='open' WHERE id='c'", [])?;
    std::fs::remove_dir(&original)?;
    let db = store.lock()?;
    db.execute(
        "UPDATE projects SET display_name='Renamed',version=version+1 WHERE id='p'",
        [],
    )?;
    review.require_project(&db, "p", Some("c"))?;
    let mut changed = review.clone();
    changed.repository_path = "/other".into();
    assert!(changed.require_project(&db, "p", Some("c")).is_err());
    changed = review.clone();
    changed.repository_identity = "git:/other/.git".into();
    assert!(changed.require_project(&db, "p", Some("c")).is_err());
    db.execute("UPDATE chats SET boot=?1 WHERE id='c'", [BOOT])?;
    drop(db);
    let refreshed = desktop()?;
    let target = &refreshed["chat"]["rows"][0];
    let close = store::command(
        &app,
        json!({
            "kind":"close", "operation_id":uuid::Uuid::new_v4().to_string(),
            "chat_id":target["id"], "epoch":target["epoch"], "expected_version":target["version"]
        }),
    )?;
    assert_eq!(close.state, "closing");
    // The actor has no live worker. A requested close alone cannot release ownership.
    held()?;
    sessions::recover_on_boot(
        &store,
        "darwin:bootsessionuuid:20202020-2020-4020-8020-202020202020",
    )?;
    assert!(review
        .require_project(&*store.lock()?, "p", Some("c"))
        .is_err());
    assert!(checks.holds(&store)?.is_empty());
    assert_eq!(desktop()?["chat"]["rows"][0]["folder_unverified"], false);
    // The same scheduler reaches the independent setup requirement for B
    // without a restart. Closing a chat cannot grant the missing setup.
    let resumed = scheduler.claim_next_with_decision()?;
    assert!(resumed.plan.is_none());
    let next = resumed.decision.unwrap();
    assert_eq!(next.subject.task_id.as_deref(), Some("waiting"));
    assert_ne!(next.reason_code, "scheduler.chat_folder_unverified");
    let db = store.lock()?;

    review.version = 4;
    review.display_name = "Renamed".into();
    review.require_current(&db, "p")?;
    db.execute(
        "UPDATE projects SET internal_purpose='provider_validation' WHERE id='p'",
        [],
    )?;
    assert!(review.require_current(&db, "p").is_err());
    drop(db);
    drop(store);
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn chat_original_claim_and_delivery_exclusions_work_in_both_directions() -> Result<()> {
    let store = Store::open(Path::new(":memory:"))?;
    let db = store.lock()?;
    db.execute_batch("INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
        VALUES('p','Project','/repo','git:/repo/.git','base','now','now');
        INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at) VALUES('t','p','Task','ready','now','now');
        INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
        VALUES('a','t','context','ready','base',1,'running','now','now');")?;
    insert_chat(&db, "c", "/repo/subfolder")?;
    protection::check_lease(&db, "c")?;
    let claim =
        "INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
        VALUES('claim','t','a','git:/repo/.git','reserved','now','now')";
    let delivery="INSERT INTO operation_receipts VALUES('apply','git:/repo/.git','taskdeck_delivery_pending','hash','{}','now')";
    let healthy = std::env::temp_dir().canonicalize()?;
    insert_chat(&db, "healthy", healthy.to_str().unwrap())?;
    db.execute(
        "UPDATE chats SET folder_key=?1 WHERE id='healthy'",
        [protection::folder_key(&healthy)?],
    )?;
    drop(db);
    let checks = protection::FolderChecks::default();
    let (ready, release) = checks.pause_next("c");
    let started = std::time::Instant::now();
    let held = checks.holds(&store)?;
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    ready.recv_timeout(std::time::Duration::from_secs(5))?;
    assert_eq!(held[0].id, "c");
    assert!(!checks.quiet());

    // A recording change must not launch a second probe of the stalled
    // path. If it does, the second gate occupies the last worker.
    let pause = Command::Pause(Target {
        chat_id: "healthy".into(),
        epoch: "healthy".into(),
        expected_version: 1,
        operation_id: uuid::Uuid::new_v4().to_string(),
    });
    let Command::Pause(target) = &pause else {
        unreachable!()
    };
    assert_eq!(store::update(&*store.lock()?, &pause, target)?, "paused");
    let (duplicate, _second_release) = checks.pause_next("c");
    let verified = checks.verified(&store)?;
    assert!(matches!(
        duplicate.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Disconnected)
    ));
    assert_eq!(verified.len(), 1);
    assert_eq!(verified[0].id, "healthy");
    assert_eq!(verified[0].version, 2);
    let chat = super::desktop_projection(&*store.lock()?, Ok(()), &verified)?;
    assert_eq!(chat["rows"][0]["id"], "healthy");
    assert_eq!(chat["rows"][0]["folder_unverified"], false);
    assert_eq!(chat["rows"][1]["folder_unverified"], true);
    let held = checks.holds(&store)?;
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].id, "c");
    store
        .lock()?
        .execute("UPDATE chats SET state='closed' WHERE id='c'", [])?;
    assert!(checks.holds(&store)?.is_empty());
    assert!(!checks.quiet());
    release.send(())?;
    checks.finish();
    assert!(checks.quiet());
    store.lock()?.execute_batch(
        "DELETE FROM chats WHERE id='healthy';
        UPDATE chats SET state='held' WHERE id='c';",
    )?;
    let db = store.lock()?;
    assert!(db
        .execute(claim, [])
        .unwrap_err()
        .to_string()
        .contains("Original folder"));
    assert!(db
        .execute(delivery, [])
        .unwrap_err()
        .to_string()
        .contains("publication or merge"));
    assert!(db
        .execute("UPDATE projects SET repository_path='/new'", [])
        .is_err());
    db.execute("UPDATE chats SET state='closed'", [])?;
    db.execute(claim, [])?;
    insert_chat(&db, "other", "/repo-other")?;
    protection::check_lease(&db, "other")?;
    db.execute(
        "UPDATE chats SET repository_identity='git:/repo/.git' WHERE id='other'",
        [],
    )?;
    assert!(protection::check_lease(&db, "other").is_err());
    db.execute("UPDATE claims SET state='released'", [])?;
    db.execute("UPDATE chats SET state='closed'", [])?;
    db.execute(
        "INSERT INTO operation_receipts VALUES('push','other','pull_request_v5','hash',
        json_object('sequence',0,'state','pushing','target',json_object('project_id','p')),'now')",
        [],
    )?;
    assert!(db
        .execute("UPDATE claims SET state='reserved' WHERE id='claim'", [])
        .is_err());
    insert_chat(&db, "pending", "/repo")?;
    assert!(protection::check_lease(&db, "pending").is_err());
    db.execute(
        "UPDATE operation_receipts SET result_json=json_set(result_json,'$.state','open')
        WHERE operation_id='push'",
        [],
    )?;
    protection::check_lease(&db, "pending")?;
    db.execute("UPDATE chats SET state='closed'", [])?;
    db.execute(delivery, [])?;
    insert_chat(&db, "third", "/repo")?;
    assert!(protection::check_lease(&db, "third").is_err());
    Ok(())
}

fn insert_checkout_chat(
    db: &rusqlite::Connection,
    id: &str,
    checkout: &crate::workspace::RepositoryInfo,
) -> Result<()> {
    insert_chat(db, id, checkout.root.to_str().unwrap())?;
    db.execute(
        "UPDATE chats SET folder_key=?2,repository_identity=?3 WHERE id=?1",
        params![
            id,
            protection::folder_key(&checkout.root)?,
            checkout.identity
        ],
    )?;
    Ok(())
}

#[test]
fn chat_linked_checkouts_preserve_identity_and_admit_only_separate_claims() -> Result<()> {
    use crate::workspace::{self, checkout_identity, inspect_for_registration};

    let root = std::env::temp_dir()
        .canonicalize()?
        .join(format!("agentpane-chat-checkouts-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root)?;
    let project = crate::server::web_operation_tests::server_test_repository(&root, 1);
    let task_path = root.join("task-checkout");
    workspace::create_detached_worktree(&project, &task_path, &project.head)?;
    let sibling_path = root.join("sibling-checkout");
    let added = workspace::workspace_git_command(&project.root)?
        .args(["worktree", "add", "-q", "--detach"])
        .arg(&sibling_path)
        .arg(&project.head)
        .output()?;
    assert!(
        added.status.success(),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );
    let task = inspect_for_registration(&task_path)?;
    let sibling = inspect_for_registration(&sibling_path)?;
    workspace::require_isolated_worktree(&project.root, &task.root)?;

    let checkouts = [&project, &task, &sibling];
    let mut physical_keys = std::collections::HashSet::new();
    for (index, checkout) in checkouts.into_iter().enumerate() {
        assert_eq!(checkout.head, project.head);
        assert_eq!(checkout.common_directory, project.common_directory);
        assert_eq!(checkout.identity, project.identity);
        assert!(physical_keys.insert(protection::folder_key(&checkout.root)?));
        std::fs::write(checkout.root.join("file-0"), format!("Checkout {index}"))?;
    }
    for (index, checkout) in checkouts.into_iter().enumerate() {
        assert_eq!(
            std::fs::read_to_string(checkout.root.join("file-0"))?,
            format!("Checkout {index}")
        );
    }

    let alias = root.join("task-alias");
    std::os::unix::fs::symlink(&task.root, &alias)?;
    let aliased = inspect_for_registration(&alias)?;
    assert_eq!(aliased.root, task.root);
    assert_eq!(checkout_identity(&aliased)?, checkout_identity(&task)?);
    assert!(protection::folder_key(&alias)
        .unwrap_err()
        .to_string()
        .contains("without links or aliases"));

    let store = Store::open(Path::new(":memory:"))?;
    let mut db = store.lock()?;
    db.execute(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
        VALUES('p','Project',?1,?2,?3,'now','now')",
        params![project.root.to_str().unwrap(), project.identity, project.head],
    )?;
    db.execute_batch("INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at) VALUES('t','p','Task','ready','now','now');
        INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
        SELECT 'a','t','context','ready',base_revision,1,'running','now','now' FROM projects WHERE id='p';")?;
    let reserve_workspace = |db: &rusqlite::Connection| {
        db.execute(
            "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
            VALUES('w','a',?1,?2,?3,?3,?4,'reserved','now','now')",
            params![
                task.identity,
                task.root.to_str().unwrap(),
                task.head,
                json!({
                    "workspace_mode": "isolated_worktree",
                    "workspace_ownership": "owned_worktree"
                })
                .to_string()
            ],
        )
    };
    let claim_run_alone = |db: &rusqlite::Connection| {
        db.execute(
            "INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at,separate_workspace)
            VALUES('claim','t','a',?1,'reserved','now','now',NULL)",
            [&task.identity],
        )
    };
    let assert_lease_refused = |db: &rusqlite::Connection, id: &str| {
        let refusal = protection::check_lease(db, id).unwrap_err();
        assert!(
            refusal.to_string().contains("This folder conflicts"),
            "{refusal:#}"
        );
    };

    // Each case rolls back when its transaction drops.
    {
        let chat_first = db.transaction()?;
        insert_checkout_chat(&chat_first, "original", &project)?;
        protection::check_lease(&chat_first, "original")?;
        reserve_workspace(&chat_first)?;
        claim_run_alone(&chat_first)?;
        protection::check_lease(&chat_first, "original")?;
    }
    {
        let task_first = db.transaction()?;
        reserve_workspace(&task_first)?;
        claim_run_alone(&task_first)?;
        insert_checkout_chat(&task_first, "original", &project)?;
        protection::check_lease(&task_first, "original")?;
        task_first.execute("UPDATE chats SET state='closed' WHERE id='original'", [])?;
        insert_checkout_chat(&task_first, "same", &task)?;
        assert_lease_refused(&task_first, "same");
    }
    {
        let same_checkout = db.transaction()?;
        insert_checkout_chat(&same_checkout, "same", &task)?;
        protection::check_lease(&same_checkout, "same")?;
        for state in ["open", "held"] {
            same_checkout.execute("UPDATE chats SET state=?1", [state])?;
            assert!(reserve_workspace(&same_checkout)
                .unwrap_err()
                .to_string()
                .contains("Close the chat in this workspace first."));
        }
        same_checkout.execute("UPDATE chats SET state='closed'", [])?;
        reserve_workspace(&same_checkout)?;
        claim_run_alone(&same_checkout)?;
    }
    {
        let two_chats = db.transaction()?;
        insert_checkout_chat(&two_chats, "first", &project)?;
        insert_checkout_chat(&two_chats, "second", &sibling)?;
        assert_lease_refused(&two_chats, "second");
        two_chats.execute("UPDATE chats SET state='held' WHERE id='first'", [])?;
        assert_lease_refused(&two_chats, "second");
        two_chats.execute("UPDATE chats SET state='closed' WHERE id='first'", [])?;
        protection::check_lease(&two_chats, "second")?;
    }

    insert_checkout_chat(&db, "sibling", &sibling)?;
    drop(db);
    protection::check_folders(&store)?;
    let recorded_key = protection::folder_key(&sibling.root)?;
    let recorded_identity = checkout_identity(&sibling)?;
    // The retired folder stays alive so its inode cannot be reused.
    let retired = root.join("retired-checkout");
    std::fs::rename(&sibling.root, &retired)?;
    std::fs::create_dir(&sibling.root)?;
    std::fs::copy(retired.join(".git"), sibling.root.join(".git"))?;
    let replacement = inspect_for_registration(&sibling.root)?;
    assert_eq!(replacement.root, sibling.root);
    assert_eq!(replacement.identity, sibling.identity);
    assert_eq!(replacement.head, sibling.head);
    assert_ne!(checkout_identity(&replacement)?, recorded_identity);
    assert_ne!(protection::folder_key(&replacement.root)?, recorded_key);
    assert_eq!(protection::folder_key(&retired)?, recorded_key);
    assert!(protection::check_folders(&store)
        .unwrap_err()
        .to_string()
        .contains("moved or changed identity"));
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn chat_native_policy_guards_the_app_and_leaves_the_limited_policy_intact() -> Result<()> {
    let (root, app, ..) = crate::server::web_operation_tests::server_test_application();
    let home = Path::new("/synthetic-cli-home");
    let folder = home.join("project");
    let native = native::policy(&app, home, &folder)?;
    let app_root = app.paths.root.display();
    let sockets = app.paths.socket_dir.display();
    let program = std::env::current_exe()?.canonicalize()?;
    let program = program.display();
    let (owner, ..) = crate::service::owner_identity()?;
    let owner = owner.display();
    let repository = crate::workspace::RepositoryInfo {
        root: folder.clone(),
        common_directory: folder.join(".git"),
        identity: "git:/synthetic-cli-home/project/.git".into(),
        head: "base".into(),
        branch: None,
        dirty: false,
    };
    let terminal = format!(
        r##"(version 1)
(allow default)
(deny network-outbound (remote unix-socket (regex #"/(control|role)[.]sock$")))
(deny file-read* file-write* (regex #"^/(private/)?tmp/agentpane-[0-9a-f]+/")
    (regex #"/(AgentPane[.]app|[.]agentpane|[.]trip|trip-explorer-workflow|Application Support/AgentPane|hooks/v1)(/|$)")
    (regex #"/(state/agentpane[.]sqlite3|run/instance[.](json|lock)|agentpane[.]jsonl|database[.]sqlite3|transcripts/|artifacts/)"))
(deny file-write* (regex #"/([.]git|AGENTS[.]md|CLAUDE[.]md)(/|$)"))
(deny file-read* file-write* (subpath "{app_root}"))
(deny file-read* file-write* (subpath "{sockets}"))
(deny file-read* file-write* (subpath "{app_root}.backups"))
(deny file-read* file-write* (subpath "{program}"))
(deny file-read* file-write* (subpath "/Applications/AgentPane.app"))
(deny file-read* file-write* (subpath "{owner}/Library/Application Support/AgentPane"))
(deny file-read* file-write* (subpath "{owner}/Library/Caches/AgentPane"))
(deny file-read* file-write* (subpath "{owner}/Library/Logs/AgentPane"))
(deny file-read* file-write* (subpath "{owner}/Library/LaunchAgents"))
(deny file-read* file-write* (subpath "{owner}/Applications/AgentPane.app"))
(deny file-read* file-write* (subpath "{owner}/.ssh"))
(deny file-read* file-write* (subpath "{owner}/.aws"))
(deny file-read* file-write* (subpath "{owner}/.codex"))
(deny file-read* file-write* (subpath "{owner}/.claude/skills/trip-explorer-workflow"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/Library/Application Support/AgentPane"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/Library/Caches/AgentPane"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/Library/Logs/AgentPane"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/Library/LaunchAgents"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/Applications/AgentPane.app"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/.ssh"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/.aws"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/.codex"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/.claude/skills/trip-explorer-workflow"))
(deny file-write* (subpath "/synthetic-cli-home/project/.git"))
"##
    );
    let print = format!(
        r##"(version 1)
(allow default)
(deny network-outbound (remote unix-socket (regex #"/(control|role)[.]sock$")))
(deny file-read* file-write* (regex #"^/(private/)?tmp/agentpane-[0-9a-f]+/")
    (regex #"/(AgentPane[.]app|[.]agentpane|[.]trip|trip-explorer-workflow|Application Support/AgentPane|hooks/v1)(/|$)")
    (regex #"/(state/agentpane[.]sqlite3|run/instance[.](json|lock)|agentpane[.]jsonl|database[.]sqlite3|transcripts/|artifacts/)"))
(deny file-write* (regex #"/([.]git|AGENTS[.]md|CLAUDE[.]md)(/|$)"))
(deny file-read* file-write* (subpath "{app_root}"))
(deny file-read* file-write* (subpath "{sockets}"))
(deny file-read* file-write* (subpath "{app_root}.backups"))
(deny file-read* file-write* (subpath "{program}"))
(deny file-read* file-write* (subpath "/Applications/AgentPane.app"))
(deny file-read* file-write* (subpath "{owner}/Library/Keychains"))
(deny file-read* file-write* (subpath "{owner}/Library/Application Support/AgentPane"))
(deny file-read* file-write* (subpath "{owner}/Library/Caches/AgentPane"))
(deny file-read* file-write* (subpath "{owner}/Library/Logs/AgentPane"))
(deny file-read* file-write* (subpath "{owner}/Library/LaunchAgents"))
(deny file-read* file-write* (subpath "{owner}/Applications/AgentPane.app"))
(deny file-read* file-write* (subpath "{owner}/.ssh"))
(deny file-read* file-write* (subpath "{owner}/.aws"))
(deny file-read* file-write* (subpath "{owner}/.codex"))
(deny file-read* file-write* (subpath "{owner}/.claude/skills/trip-explorer-workflow"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/Library/Keychains"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/Library/Application Support/AgentPane"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/Library/Caches/AgentPane"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/Library/Logs/AgentPane"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/Library/LaunchAgents"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/Applications/AgentPane.app"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/.ssh"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/.aws"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/.codex"))
(deny file-read* file-write* (subpath "/synthetic-cli-home/.claude/skills/trip-explorer-workflow"))
(deny file-write* (subpath "/synthetic-cli-home/project/.git"))
"##
    );
    for (mode, expected) in [
        (protection::SessionMode::Terminal, &terminal),
        (protection::SessionMode::Print, &print),
    ] {
        let limited = protection::policy(&app, home, &folder, Some(&repository), mode)?;
        assert_eq!(&limited, expected);
    }
    for rule in [
        format!(r#"(deny file-read* file-write* (subpath "{app_root}"))"#),
        r#"(remote unix-socket (regex #"/(control|role)[.]sock$"))"#.into(),
    ] {
        assert!(native.contains(&rule), "{rule}");
    }
    for rule in [
        "[.]trip|trip-explorer-workflow",
        "AGENTS[.]md",
        "/synthetic-cli-home/.ssh",
        "/synthetic-cli-home/.claude/skills/trip-explorer-workflow",
    ] {
        assert!(terminal.contains(rule), "{rule}");
        assert!(!native.contains(rule), "{rule}");
    }
    for refused in [app.paths.root.join("state"), home.join(".ssh/keys")] {
        assert!(native::policy(&app, home, &refused).is_err());
    }

    let mut open = json!({"kind":"open_native_shell","operation_id":uuid::Uuid::new_v4(),
        "expected_version":1,"title":"Shell","location":{"kind":"scratch"},
        "consent":{"review_key":"a".repeat(64),"allow_account_access":true}});
    assert!(super::native_command(&open));
    open["consent"]["allow_account_access"] = false.into();
    assert!(!super::valid_command(&open));
    std::fs::remove_dir(&app.paths.socket_dir)?;
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn chat_native_protects_managed_worktrees_from_git_prune() -> Result<()> {
    use crate::workspace::{self, cleanup};
    use std::os::unix::fs::PermissionsExt;

    let (root, app, ..) = crate::server::web_operation_tests::server_test_application();
    let project = crate::server::web_operation_tests::server_test_repository(&root, 1);
    let git = |arguments: &[&str]| -> Result<String> {
        let output = workspace::workspace_git_command(&project.root)?
            .args(arguments)
            .output()?;
        let text = String::from_utf8([output.stdout, output.stderr].concat())?;
        assert!(output.status.success(), "{text}");
        Ok(text)
    };
    let lock = |name: &str| {
        project
            .common_directory
            .join("worktrees")
            .join(name)
            .join("locked")
    };
    let copies = app.paths.artifacts.join("worktrees");
    app.store.lock()?.execute(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
         VALUES('locks','Locks',?1,?2,?3,'now','now')",
        params![project.root.to_str(), project.identity, project.head],
    )?;
    for name in ["managed", "personal"] {
        let copy = copies.join(name);
        let path = copy.to_str().unwrap();
        workspace::create_detached_worktree(&project, &copy, &project.head)?;
        assert_eq!(
            std::fs::read_to_string(lock(name))?,
            format!("AgentPane task copy {name}\n")
        );
        git(&["worktree", "unlock", path])?;
        app.store.lock()?.execute_batch(&format!(
            "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
               VALUES('{name}','locks','{name}','ready','now','now');
             INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
               VALUES('{name}','{name}','{name}','ready','base',1,'running','now','now');
             INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
               VALUES('{name}','{name}','{}','{path}','base','base',
                 json_object('workspace_ownership','owned_worktree'),'ready','now','now');",
            project.identity
        ))?;
    }
    let personal = copies.join("personal");
    git(&[
        "worktree",
        "lock",
        "--reason",
        "mine",
        personal.to_str().unwrap(),
    ])?;
    let control = app.paths.root.join("control");
    workspace::create_detached_worktree(&project, &control.join("unlocked"), &project.head)?;
    assert!(!lock("unlocked").exists());

    app.store.lock()?.execute(
        "INSERT INTO workspace_cleanup VALUES('personal','cleanup_held','',1,NULL,'saved')",
        [],
    )?;
    let refusal = cleanup::protect_registrations(&app).err().unwrap();
    assert!(refusal.to_string().contains("personal"), "{refusal:#}");
    assert!(!lock("managed").exists(), "a refused opening adds no lock");
    app.store
        .lock()?
        .execute("DELETE FROM workspace_cleanup", [])?;

    drop(cleanup::protect_registrations(&app)?);
    assert_eq!(
        std::fs::read_to_string(lock("managed"))?,
        "AgentPane task copy managed\n"
    );
    assert_eq!(std::fs::read_to_string(lock("personal"))?, "mine\n");

    let permit = |mode| -> Result<()> {
        for folder in [&copies, &control] {
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode))?;
        }
        Ok(())
    };
    permit(0o000)?;
    let pruned = git(&[
        "worktree",
        "prune",
        "--dry-run",
        "--verbose",
        "--expire",
        "now",
    ]);
    permit(0o700)?;
    let pruned = pruned?;
    assert!(pruned.contains("worktrees/unlocked"), "{pruned}");
    assert!(!pruned.contains("worktrees/managed"), "{pruned}");
    assert!(!pruned.contains("worktrees/personal"), "{pruned}");

    std::fs::remove_dir(&app.paths.socket_dir)?;
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn chat_native_checkout_coexists_only_with_a_separate_task_workspace() -> Result<()> {
    let store = Store::open(Path::new(":memory:"))?;
    let mut db = store.lock()?;
    db.execute_batch("INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
        VALUES('p','Project','/repo','git:/repo/.git','base','now','now');
        INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at) VALUES('t','p','Task','ready','now','now');
        INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
        VALUES('a','t','context','ready','base',1,'running','now','now');")?;
    let open_terminal = |db: &rusqlite::Connection, folder: &str, recorded: &str| -> Result<()> {
        db.execute(
            "INSERT INTO chats(id,epoch,title,project_id,folder,folder_key,repository_identity,boot,keyboard_requested,state,reason)
             VALUES('c','c','Personal','p',?1,'1:2','git:/repo/.git',?2,1,'open','')",
            params![folder, BOOT],
        )?;
        let receipt = json!({"entity_id":"c","entity_kind":"chat","state":"opening",
            "detail":{"native":{"version":1,"location":{"kind":"checkout","path":recorded,
                "folder_key":"1:2","project":{"id":"p","version":1},
                "repository":{"identity":"git:/repo/.git"}}}}});
        db.execute(
            "INSERT INTO operation_receipts VALUES('open','desktop_chat','chat_command','hash',?1,'now')",
            [receipt.to_string()],
        )?;
        Ok(())
    };
    let start_task = |db: &rusqlite::Connection| {
        db.execute_batch("INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
            VALUES('w','a','git:/repo/.git','/worktree','base','base','{\"workspace_mode\":\"isolated_worktree\",\"workspace_ownership\":\"owned_worktree\"}','reserved','now','now');
            INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
            VALUES('claim','t','a','git:/repo/.git','reserved','now','now');")
    };
    let held = |db: &rusqlite::Connection| {
        let hold = super::project_hold("'p'");
        db.query_row(&format!("SELECT {hold}"), [], |r| r.get::<_, bool>(0))
    };

    for terminal_first in [true, false] {
        let order = db.transaction()?;
        if terminal_first {
            open_terminal(&order, "/repo", "/repo")?;
            start_task(&order)?;
        } else {
            start_task(&order)?;
            open_terminal(&order, "/repo", "/repo")?;
        }
        protection::check_lease(&order, "c")?;
        assert!(!held(&order)?);
        order.execute("UPDATE chats SET state='held'", [])?;
        assert!(held(&order)?, "a lost terminal keeps the whole project");
    }
    {
        let unproven = db.transaction()?;
        open_terminal(&unproven, "/repo", "/elsewhere")?;
        assert!(held(&unproven)?);
    }
    let overlap = db.transaction()?;
    start_task(&overlap)?;
    open_terminal(&overlap, "/worktree", "/worktree")?;
    assert!(protection::check_lease(&overlap, "c").is_err());
    Ok(())
}

#[test]
fn chat_interrupted_owner_holds_until_verified_reboot() -> Result<()> {
    let store = Store::open(Path::new(":memory:"))?;
    insert_chat(&*store.lock()?, "c", "/repo")?;
    store
        .lock()?
        .execute("UPDATE chats SET keyboard_requested=1 WHERE id='c'", [])?;
    let delete = |version| {
        Command::DeleteRecording(Target {
            chat_id: "c".into(),
            epoch: "c".into(),
            expected_version: version,
            operation_id: uuid::Uuid::new_v4().to_string(),
        })
    };
    sessions::recover_on_boot(&store, BOOT)?;
    {
        let db = store.lock()?;
        assert!(store::require_closed(&db).is_err());
        let state = store::projection(&db, Some(Ok(())))?;
        assert_eq!(state["rows"][0]["state"], "held");
        assert_eq!(state["rows"][0]["keyboard_available"], false);
        assert_eq!(state["rows"][0]["attachment_revision"], 1);
        assert_eq!(state["rows"][0]["gaps"], 1);
        let command = delete(2);
        let Command::DeleteRecording(target) = &command else {
            unreachable!()
        };
        assert!(store::update(&db, &command, target).is_err());
    }
    sessions::recover_on_boot(&store, "unknown")?;
    assert!(store::require_closed(&*store.lock()?).is_err());
    sessions::recover_on_boot(
        &store,
        "darwin:bootsessionuuid:20202020-2020-4020-8020-202020202020",
    )?;
    let db = store.lock()?;
    store::require_closed(&db)?;
    assert_eq!(store::projection(&db, Some(Ok(())))?["rows"][0]["gaps"], 1);
    let command = delete(4);
    let Command::DeleteRecording(target) = &command else {
        unreachable!()
    };
    assert_eq!(store::update(&db, &command, target)?, "deleted");
    assert_eq!(store::projection(&db, Some(Ok(())))?["rows"], json!([]));
    insert_chat(&db, "held", "/held")?;
    db.execute(
        "UPDATE chats SET state='held',reason='Waiting for a child' WHERE id='held'",
        [],
    )?;
    drop(db);
    sessions::recover_on_boot(&store, BOOT)?;
    let db = store.lock()?;
    assert!(store::require_closed(&db).is_err());
    assert_eq!(store::projection(&db, Some(Ok(())))?["rows"][0]["gaps"], 1);
    let retry = Command::Close(Target {
        chat_id: "held".into(),
        epoch: "held".into(),
        expected_version: 2,
        operation_id: uuid::Uuid::new_v4().to_string(),
    });
    let Command::Close(target) = &retry else {
        unreachable!()
    };
    assert_eq!(store::update(&db, &retry, target)?, "closing");
    drop(db);
    sessions::hold_interrupted(&store, "held")?;
    let db = store.lock()?;
    assert!(store::require_closed(&db).is_err());
    let state = store::projection(&db, Some(Ok(())))?;
    assert_eq!(state["rows"][0]["state"], "held");
    assert_eq!(state["rows"][0]["gaps"], 1);
    Ok(())
}
