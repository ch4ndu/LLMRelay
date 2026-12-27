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
        profile: mobile::profile()["id"].as_str().unwrap().into(),
        acknowledge: None,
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
    wire["profile"] = json!("obsolete");
    assert!(validate(&current, &serde_json::from_value(wire.clone())?).is_err());
    wire.as_object_mut().unwrap().remove("profile");
    assert!(serde_json::from_value::<Request>(wire).is_err());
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
            reserve(db, &call(&app, &grant, &write), &current, &request)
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
    assert!(reserve(
        &*app.store.lock()?,
        &call(&app, &grant, &write),
        &empty,
        &request
    )
    .is_err());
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
fn failed_final_write_needs_exact_acknowledgement_and_verified_exit() -> Result<()> {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    for quiet in [false, true] {
        let (root, app, ..) = server_test_application();
        let mut grant = scope();
        grant.config.features.push(Feature::Chat);
        let old = intent(&grant, Feature::Chat, Target::Project {})?;
        let next = intent(&grant, Feature::Chat, Target::Project {})?;
        let first = call(&app, &grant, &old);
        let second = call(&app, &grant, &next);
        let empty = mobile::history(&app, &grant.grant, "project")?;
        let launches = Arc::new(AtomicUsize::new(0));
        let counter = launches.clone();
        app.store.lock()?.execute_batch(
            "CREATE TEMP TRIGGER fail_final BEFORE UPDATE OF result_json ON operation_receipts
             WHEN json_extract(OLD.result_json,'$.state')='mobile_pending'
             BEGIN SELECT RAISE(FAIL,'synthetic failure'); END;",
        )?;
        first.enqueue_with(
            |db| reserve(db, &first, &empty, &send(&empty, Mode::New)),
            move |job| {
                job.chat_spawning();
                counter.fetch_add(1, Ordering::SeqCst);
                mobile::replace(
                    job,
                    Conversation {
                        epoch: Uuid::new_v4(),
                        interrupted: true,
                        ..Default::default()
                    },
                )?;
                if quiet {
                    job.chat_stopped();
                }
                Ok(Outcome::Applied)
            },
            |work| {
                work();
                Ok(())
            },
        )?;
        let current = mobile::history(&app, &grant.grant, "project")?;
        assert_eq!(old.existing(&app, &grant)?.unwrap()["state"], "UNCERTAIN");
        let mut review = send(&current, Mode::New);
        {
            let db = app.store.lock()?;
            assert_eq!(db.query_row(
                "SELECT json_extract(result_json,'$.state') FROM operation_receipts WHERE operation_id=?1",
                [&old.id], |r| r.get::<_, String>(0)
            )?, "mobile_pending");
            let state = reservation(&db, &second, &current)?;
            assert_eq!(
                state.availability(true, true),
                if quiet { "recoverable" } else { "recovery" }
            );
            if quiet {
                assert!(
                    matches!(state, Reservation::Recover { operation, .. } if operation == old.key.operation)
                );
            } else {
                assert!(matches!(state, Reservation::Mac));
            }
            assert!(reserve(&db, &second, &current, &review).is_err());
            if let Request::Send { acknowledge, .. } = &mut review {
                *acknowledge = Some(old.key.operation);
            }
            // A failed acknowledgement cannot retire the old operation.
            assert!(reserve(&db, &second, &current, &review).is_err());
            db.execute_batch("DROP TRIGGER fail_final")?;
        }
        let result = second.enqueue_with(
            |db| reserve(db, &second, &current, &review),
            move |job| {
                mobile::replace(
                    job,
                    Conversation {
                        epoch: Uuid::new_v4(),
                        ..Default::default()
                    },
                )?;
                Ok(Outcome::Applied)
            },
            |work| {
                work();
                Ok(())
            },
        );
        assert_eq!(result.is_ok(), quiet);
        let saved = old.existing(&app, &grant)?.unwrap();
        assert_eq!(saved["state"], "UNCERTAIN");
        assert_eq!(saved["chatAcknowledged"] == true, quiet);
        if quiet {
            let fresh = mobile::history(&app, &grant.grant, "project")?;
            assert_ne!(current.epoch, fresh.epoch);
            assert!(fresh.turns.is_empty() && !fresh.interrupted);
            assert_eq!(next.existing(&app, &grant)?.unwrap()["state"], "APPLIED");
            assert_eq!(
                reservation(&*app.store.lock()?, &second, &fresh)?.availability(true, true),
                "ready"
            );
        }
        assert!(first
            .enqueue_with(
                |_| panic!("re-admitted"),
                |_| panic!("replayed"),
                |_| panic!("restarted")
            )
            .is_err());
        assert_eq!(launches.load(Ordering::SeqCst), 1);
        std::fs::remove_dir_all(root)?;
    }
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
