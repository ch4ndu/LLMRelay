use super::*;
use crate::checks::{seeded_drain_service, temp_root};
use std::fs;
use uuid::Uuid;

const OS_BOOT: &str = "darwin:bootsessionuuid:00000000-0000-4000-8000-000000000001";

fn pending_verify(db: &Connection, authorization: &str) -> Result<wire::Command> {
    let body = serde_json::json!({
        "kind":"target_review", "operation_id":Uuid::new_v4().to_string(),
        "target":{"project_id":"p","task_id":"t","attempt_id":"a","task_version":1},
        "proposal_id":Uuid::new_v4().to_string(), "authorization":authorization,
        "decision":{"action":"verify"}
    });
    let command = wire::command(wire::COMMAND, &body)?;
    db.execute(
        "INSERT INTO target_operations(operation_id,task_id,attempt_id,task_version,
            action,request_hash,state,created_at,result_json)
         VALUES(?1,'t','a',1,'verify',?2,'pending','now',?3)",
        params![
            command.operation_id,
            command.request_hash()?,
            serde_json::json!({"request":body}).to_string()
        ],
    )?;
    Ok(command)
}

fn interim(db: &Connection, id: &str) -> Result<serde_json::Value> {
    let raw: String = db.query_row(
        "SELECT result_json FROM target_operations WHERE operation_id=?1",
        [id],
        |r| r.get(0),
    )?;
    Ok(serde_json::from_str(&raw)?)
}

#[cfg(target_os = "macos")]
#[test]
fn combined_check_detects_cross_file_failure() -> Result<()> {
    let (path, _cleanup) = temp_root("combined-contract");
    let (store, _service) = seeded_drain_service(&path, "ordinary");
    let db = store.admission_connection()?;
    let root = path.canonicalize()?.join("private");
    fs::create_dir(&root)?;
    fs::write(root.join("caller"), "lookup(id)")?;
    let check = |signature: &str| -> Result<(CheckOutcome, String)> {
        fs::write(root.join("api"), signature)?;
        let mut files = Files::capture(&root, &|| true)?;
        let (spec, proof) = files.prepare(SelectedCommand {
            workspace: root.to_str().unwrap(),
            kind: "structured_argv",
            executable: Some("/usr/bin/cmp".into()),
            arguments: Some(r#"["caller","api"]"#),
            shell: None,
            cwd: ".",
            timeout_seconds: 5,
            revision: 1,
            relevant_inputs: r#"["caller"]"#,
        })?;
        let command = files.command(&spec)?;
        let request = pending_verify(&db, &proof)?;
        claim(&db, &request, &request.request_hash()?, OS_BOOT)?;
        files.verify()?;
        let outcome = launch(
            &db,
            &request,
            0,
            command,
            Duration::from_secs(spec.timeout_seconds),
            || true,
            || checked_writer(&db, |_| true),
        )?;
        files.verify()?;
        assert_eq!(
            db.execute(
                "UPDATE target_operations SET state='applied'
                 WHERE operation_id=?1 AND json_extract(result_json,'$.session')>0",
                [&request.operation_id],
            )?,
            1
        );
        Ok((outcome, proof))
    };
    let (original, reviewed) = check("lookup(id)")?;
    let (combined, changed) = check("lookup(key, id)")?;
    assert_eq!(original, CheckOutcome::Passed);
    assert_eq!(combined, CheckOutcome::Failed);
    assert_ne!(reviewed, changed);
    Ok(())
}

#[test]
fn combined_files_reject_replacement_and_git_metadata() -> Result<()> {
    let (path, _cleanup) = temp_root("combined-files");
    fs::create_dir(&path)?;
    let root = path.canonicalize()?;
    let file = root.join("input");
    fs::write(&file, "same")?;
    assert!(Files::capture(&root, &|| false).is_err());
    let reviewed = Files::capture(&root, &|| true)?;
    fs::write(root.join("replacement"), "same")?;
    fs::rename(root.join("replacement"), file)?;
    assert!(reviewed.verify().is_err());
    fs::create_dir(root.join(".git"))?;
    assert!(Files::capture(&root, &|| true).is_err());
    Ok(())
}

#[test]
fn combined_stop_and_launch_claim_survive_lost_waiter() -> Result<()> {
    let (root, _cleanup) = temp_root("combined-stop");
    let (store, _service) = seeded_drain_service(&root, "ordinary");
    let db = store.admission_connection()?;
    let mut request = pending_verify(&db, &"a".repeat(64))?;
    request.authorization = "b".repeat(64);
    assert!(claim(&db, &request, &request.request_hash()?, OS_BOOT).is_err());
    request.authorization = "a".repeat(64);
    claim(&db, &request, &request.request_hash()?, OS_BOOT)?;
    let op = &request.operation_id;
    let body = serde_json::to_value(&request)?;
    assert_eq!(interim(&db, op)?["request"], body);
    assert_eq!(interim(&db, op)?["system_boot"], OS_BOOT);
    assert!(marker(&db, &request, 0, Some(123)).is_err());
    marker(&db, &request, 0, None)?;
    marker(&db, &request, 0, Some(123))?;
    assert!(marker(&db, &request, 0, Some(124)).is_err());
    assert_eq!(interim(&db, op)?["request"], body);
    marker(&db, &request, 1, None)?;
    drop(db);
    let reopened = store.admission_connection()?;
    assert_eq!(interim(&reopened, op)?["request"], body);
    assert!(claim(&reopened, &request, &request.request_hash()?, OS_BOOT).is_err());
    let control = store.admission_connection()?;
    control.busy_timeout(Duration::ZERO)?;
    control.execute(
        "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
         VALUES('peer','p','Peer','backlog','now','now')",
        [],
    )?;
    let (writer, current) = checked_writer(&reopened, |read| {
        let valid = interim(read, op).unwrap()["request"] == body && !stopped(read, op).unwrap();
        if read.is_autocommit() {
            control
                .execute_batch(
                    "UPDATE tasks SET title='First edit' WHERE id='peer';
                     UPDATE tasks SET title='Second edit' WHERE id='peer';",
                )
                .unwrap();
        }
        valid
    })?;
    assert!(current);
    let title: String =
        writer.query_row("SELECT title FROM tasks WHERE id='peer'", [], |r| r.get(0))?;
    assert_eq!(title, "Second edit");
    let blocked = control.execute_batch("BEGIN IMMEDIATE").unwrap_err();
    assert_eq!(
        blocked.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy)
    );
    writer.rollback()?;
    let (writer, current) = checked_writer(&reopened, |read| {
        let valid = !stopped(read, op).unwrap();
        if read.is_autocommit() {
            control
                .execute(
                    "INSERT INTO target_operations(operation_id,task_id,attempt_id,task_version,
                        action,request_hash,state,created_at,stops_operation_id)
                     VALUES(?1,'t','a',1,'stop',?2,'pending','now',?3)",
                    params![Uuid::new_v4().to_string(), "b".repeat(64), op],
                )
                .unwrap();
        }
        valid
    })?;
    assert!(!current);
    writer.rollback()?;
    assert_eq!(
        launch(
            &reopened,
            &request,
            1,
            Command::new("/not-a-check-program"),
            Duration::from_secs(1),
            || true,
            || checked_writer(&reopened, |_| true),
        )?,
        CheckOutcome::Stopped
    );
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn combined_running_stop_drains_session_and_blocks_relaunch() -> Result<()> {
    let (root, _cleanup) = temp_root("combined-running");
    let (store, _service) = seeded_drain_service(&root, "ordinary");
    let db = store.admission_connection()?;
    let control = store.admission_connection()?;
    let request = pending_verify(&db, &"a".repeat(64))?;
    claim(&db, &request, &request.request_hash()?, OS_BOOT)?;
    let op = &request.operation_id;
    let private = root.canonicalize()?.join("private");
    fs::create_dir(&private)?;
    let mut files = Files::capture(&private, &|| true)?;
    let (spec, _) = files.prepare(SelectedCommand {
        workspace: private.to_str().unwrap(),
        kind: "exact_argv",
        executable: Some("/bin/sleep".into()),
        arguments: Some(r#"["20"]"#),
        shell: None,
        cwd: ".",
        timeout_seconds: 5,
        revision: 1,
        relevant_inputs: "[]",
    })?;
    let seen = Cell::new(None);
    let outcome = launch(
        &db,
        &request,
        0,
        files.command(&spec)?,
        Duration::from_secs(spec.timeout_seconds),
        || {
            if db.is_autocommit() && seen.get().is_none() {
                let Ok(saved) = interim(&control, op) else {
                    return false;
                };
                if let Some(pid) = saved["session"].as_i64() {
                    let session = pid as i32;
                    let live = !runners::session_stopped(session).unwrap_or(true);
                    seen.set(Some((session, live)));
                    return control.execute(
                        "INSERT INTO target_operations(operation_id,task_id,attempt_id,task_version,
                            action,request_hash,state,created_at,stops_operation_id)
                         VALUES(?1,'t','a',1,'stop',?2,'pending','now',?3)",
                        params![Uuid::new_v4().to_string(), "b".repeat(64), op],
                    ).is_ok();
                }
            }
            true
        },
        || checked_writer(&db, |_| true),
    )?;
    let (session, live) = seen.get().context("No running session observed")?;
    assert!(live && stopped(&control, op)?);
    assert_eq!(outcome, CheckOutcome::Stopped);
    assert!(runners::session_stopped(session)?);
    assert!(claim(&control, &request, &request.request_hash()?, OS_BOOT).is_err());
    Ok(())
}
