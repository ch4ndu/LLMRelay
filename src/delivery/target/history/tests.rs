use super::*;
use crate::delivery::target::tests::checkpoint;
use uuid::Uuid;

const BOOT: &str = "00000000-0000-4000-8000-000000000001";

fn request(decision: Value, proposal: Option<&str>) -> Result<Command> {
    wire::command(
        wire::COMMAND,
        &json!({
            "kind":"target_review","operation_id":Uuid::new_v4().to_string(),
            "target":{"project_id":"p","task_id":"task","attempt_id":"attempt","task_version":1},
            "authorization":"a".repeat(64),"proposal_id":proposal,"decision":decision
        }),
    )
}

#[test]
fn stop_and_retry_preserve_the_original_operation() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../../../../migrations/001_initial.sql"))?;
    db.execute_batch(include_str!("../../../workflow/progression.sql"))?;
    let tx = db.unchecked_transaction()?;
    tx.execute_batch(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,
           base_revision,created_at,updated_at) VALUES('p','p','/p','repo','base','t','t');
         INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
           VALUES('task','p','task','in_progress','t','t');
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,
           status,created_at,updated_at) VALUES('attempt','task','ctx','planning','base',1,'held','t','t');",
    )?;
    let first = request(json!({"action":"compare","live":false}), None)?;
    assert!(matches!(admit(&tx, &first, BOOT)?, Admission::New));
    let Admission::Existing(pending) = admit(&tx, &first, BOOT)? else {
        panic!("duplicate comparison was admitted")
    };
    assert_eq!(pending.progress, Some(Progress::Reserved));
    assert_eq!(pending.service_boot.as_deref(), Some(BOOT));
    let mut collision = request(json!({"action":"compare","live":true}), None)?;
    collision.operation_id.clone_from(&first.operation_id);
    assert!(admit(&tx, &collision, BOOT).is_err());
    let stop = request(
        json!({"action":"stop","stops_operation_id":first.operation_id}),
        None,
    )?;
    let Admission::StopRecorded(receipt) = admit(&tx, &stop, BOOT)? else {
        panic!("stop was not recorded")
    };
    assert_eq!(receipt.request, stop);
    assert!(stopped(&tx, &first)?);
    assert_eq!(active(&tx, &first.target)?.unwrap().receipt.request, first);
    finish(&tx, &first, State::Stopped, None, None)?;
    let next = request(json!({"action":"compare","live":false}), None)?;
    assert!(matches!(admit(&tx, &next, BOOT)?, Admission::New));
    let late = request(
        json!({"action":"stop","stops_operation_id":first.operation_id}),
        None,
    )?;
    assert!(admit(&tx, &late, BOOT).is_err());
    assert!(!stopped(&tx, &next)?);
    let observed = active(&tx, &next.target)?.unwrap();
    assert_eq!(interrupt(&tx, &observed)?.state, State::Interrupted);
    assert!(latest_comparison(&tx, &next.target)?.is_none());
    Ok(())
}

#[test]
fn verification_marker_retains_session_and_rejects_incomplete_progress() -> Result<()> {
    let command = request(
        json!({"action":"verify"}),
        Some(&Uuid::new_v4().to_string()),
    )?;
    let mut marker_json = json!({"request":command,"launching":true,"check_index":0,"session":42});
    let entry = marker(marker_json.to_string(), State::Uncertain)?;
    assert_eq!(entry.receipt.request, command);
    assert_eq!(
        entry.progress,
        Some(Progress::Check {
            index: 0,
            session: Some(42)
        })
    );
    let observed = format!("linux:{BOOT}");
    marker_json["observed_boot"] = json!(observed);
    let legacy = marker(marker_json.to_string(), State::Uncertain)?;
    assert_eq!(legacy.check_boot, Some(observed));
    assert!(legacy.service_boot.is_none());
    assert!(marker(marker_json.to_string(), State::Pending).is_err());
    marker_json.as_object_mut().unwrap().remove("observed_boot");
    marker_json.as_object_mut().unwrap().remove("session");
    assert!(marker(marker_json.to_string(), State::Pending).is_err());
    Ok(())
}

#[test]
fn saved_commands_distinguish_no_checks_from_unavailable() -> Result<()> {
    let point = checkpoint();
    let comparison = Comparison {
        target_changes: vec![],
        task_changes: vec![],
        affected_inputs: vec![],
        original: vec![super::super::model::Revision {
            parent: point.source.base.clone(),
            commit: point.source.head.clone(),
            tree: "5".repeat(40),
            changes: vec![],
        }],
        combined: Combination::Clean {
            tree: point.combined_tree.clone().unwrap(),
            changes: vec![],
        },
    };
    let mut saved = Saved::capture(point, comparison, None)?;
    assert!(wire::Commands::restored(&saved).is_none());
    let unavailable = json_hash(&saved)?;
    saved.commands = Some(vec![]);
    saved.validate()?;
    assert_ne!(unavailable, json_hash(&saved)?);
    assert!(wire::Commands::restored(&saved).is_some());
    saved.point.combined_tree = None;
    assert!(saved.validate().is_err());
    Ok(())
}
