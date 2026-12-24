use super::*;
use crate::mobile::{
    access::failure,
    companion::Target,
    companion_tests::{call, intent},
    tests::scope,
};
use crate::server::web_operation_tests::server_test_application;

fn send(current: &Conversation, mode: Mode) -> Request {
    Request::Send {
        epoch: current.epoch,
        revision: version(current),
        mode,
        message: "synthetic question".into(),
        consent: true,
    }
}

#[test]
fn only_reviewed_current_context_can_continue() -> Result<()> {
    let mut current = Conversation::default();
    validate(&current, &send(&current, Mode::New))?;
    assert!(validate(&current, &send(&current, Mode::Continue)).is_err());
    current.epoch = Uuid::new_v4();
    current.turns.push(Exchange {
        message: "one".into(),
        reply: "two".into(),
    });
    let reviewed = send(&current, Mode::Continue);
    validate(&current, &reviewed)?;
    let mut wire = serde_json::to_value(&reviewed)?;
    wire["consent"] = json!(false);
    assert!(validate(&current, &serde_json::from_value(wire.clone())?).is_err());
    wire["tools"] = json!(true);
    assert!(serde_json::from_value::<Request>(wire).is_err());
    current.interrupted = true;
    assert_eq!(
        failure(validate(&current, &reviewed).unwrap_err()),
        Failure::Replaced
    );
    assert!(validate(&current, &send(&current, Mode::Continue)).is_err());
    validate(&current, &send(&current, Mode::New))?;
    current.interrupted = false;
    current.epoch = Uuid::new_v4();
    assert!(validate(&current, &reviewed).is_err());
    Ok(())
}

#[test]
fn lost_turn_cannot_relaunch_or_persist_text() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut grant = scope();
    grant.config.features.push(Feature::Chat);
    let write = intent(&grant, Feature::Chat, Target::Project {})?;
    let empty = Conversation::default();
    let request = send(&empty, Mode::New);
    let (release, wait) = std::sync::mpsc::channel();
    let pending = call(&app, &grant, &write).enqueue(
        |db| {
            let current = mobile::history(&app, &grant.grant, "project")?;
            reserve(db, &write.actor, &current, &request)
        },
        move |job| {
            wait.recv()?;
            job.handoff(|_| {
                mobile::replace(
                    job,
                    Conversation {
                        epoch: Uuid::new_v4(),
                        interrupted: true,
                        ..Default::default()
                    },
                )
            })?;
            Ok(Outcome::Uncertain)
        },
    )?;
    assert_eq!(pending["state"], "PENDING");
    assert!(reserve(&*app.store.lock()?, &write.actor, &empty, &request).is_err());
    release.send(())?;
    app.mobile.jobs.wait()?;
    assert_eq!(write.existing(&app, &grant)?.unwrap()["state"], "UNCERTAIN");
    let current = mobile::history(&app, &grant.grant, "project")?;
    assert!(current.interrupted);
    assert!(validate(&current, &request).is_err());
    assert!(!mobile::history(&app, &grant.grant, "other")?.interrupted);
    assert!(!mobile::history(&app, "replacement", "project")?.interrupted);
    let receipt: String = app.store.lock()?.query_row(
        "SELECT result_json FROM operation_receipts WHERE operation_id=?1",
        [&write.id],
        |row| row.get(0),
    )?;
    assert!(!receipt.contains("synthetic question"));
    let wrong = intent(
        &grant,
        Feature::Chat,
        Target::Task {
            task: "task".into(),
        },
    )?;
    assert!(handle(&call(&app, &grant, &wrong), request).is_err());
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn only_bounded_success_text_reaches_the_phone() -> Result<()> {
    let mut reply = json!({"type":"result","subtype":"success","is_error":false,
        "result":"synthetic reply","session_id":"ignored"});
    assert_eq!(
        mobile::parse(&serde_json::to_vec(&reply)?)?,
        "synthetic reply"
    );
    reply["is_error"] = json!(true);
    assert!(mobile::parse(&serde_json::to_vec(&reply)?).is_err());
    reply["is_error"] = json!(false);
    for invalid in ["\u{1b}[2J".to_owned(), "x".repeat(8193)] {
        reply["result"] = json!(invalid);
        assert!(mobile::parse(&serde_json::to_vec(&reply)?).is_err());
    }
    Ok(())
}
