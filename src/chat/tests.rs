use super::{protection, protocol::*, recording, sessions, store, terminal::Screen};
use crate::{domain::PeerProcessIdentity, store::Store};
use anyhow::Result;
use rusqlite::params;
use serde_json::json;
use std::path::Path;

const BOOT: &str = "darwin:bootsessionuuid:10101010-1010-4010-8010-101010101010";

fn insert_chat(db: &rusqlite::Connection, id: &str, folder: &str) -> Result<()> {
    db.execute(
        "INSERT INTO chats(id,epoch,title,folder,folder_key,boot,state,reason)
        VALUES(?1,?1,'Personal',?2,?1,?3,'open','Recording output.')",
        params![id, folder, BOOT],
    )?;
    Ok(())
}

#[test]
fn chat_open_requires_the_review_and_keyboard_choice_in_the_journal() {
    let mut body = json!({"kind":"open","operation_id":uuid::Uuid::new_v4(),"expected_version":1,
        "title":"Personal","path":null,"project_id":null,"allow_limited":true});
    assert!(!super::valid_command(&body));
    body["keyboard_requested"] = false.into();
    assert!(!super::valid_command(&body));
    body["project_review"] = serde_json::Value::Null;
    assert!(super::valid_command(&body));
    body["keyboard_requested"] = true.into();
    assert!(super::valid_command(&body));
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
    assert_eq!(state["available"], false);
    assert!(state["reason"]
        .as_str()
        .unwrap()
        .contains("current Claude conversation and account"));
    assert_eq!(state["full"], false);
    assert_eq!(state["rows"][0]["paused"], false);
    let row = &state["rows"][1];
    assert_eq!(row["id"], "a");
    assert_eq!(row["keyboard_available"], false);
    assert_eq!(row["keyboard_reason"], super::terminal::KEYBOARD_UNVERIFIED);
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
    screen.observe();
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
    request.kind = Action::Input;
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
    request.kind = Action::Input;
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
    request.kind = Action::Input;
    request.sequence = 2;
    request.expected_output = Some(21);
    assert!(screen.advance(&changed, &request, 4).is_err());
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
    db.execute("UPDATE chats SET state='held'", [])?;
    assert!(db
        .execute(claim, [])
        .unwrap_err()
        .to_string()
        .contains("Original folder"));
    assert!(db
        .execute(delivery, [])
        .unwrap_err()
        .to_string()
        .contains("applying"));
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
    db.execute(delivery, [])?;
    insert_chat(&db, "third", "/repo")?;
    assert!(protection::check_lease(&db, "third").is_err());
    Ok(())
}

#[test]
fn chat_interrupted_owner_holds_until_verified_reboot() -> Result<()> {
    let store = Store::open(Path::new(":memory:"))?;
    insert_chat(&*store.lock()?, "c", "/repo")?;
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
