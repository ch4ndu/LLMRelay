use super::*;
use crate::mobile::{
    access::failure,
    companion::{dispatch, Target},
    companion_tests::{call, intent},
    tests::{effective, live, scope},
};
use crate::server::web_operation_tests::server_test_application;
use crate::snapshot::{SnapshotEntry, SnapshotManifest};
use crate::transcript::PlainTerminalText;
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::PermissionsExt};
use uuid::Uuid;

#[test]
fn output_omits_terminal_controls_private_lines_gaps_and_partial_edges() {
    let frame = crate::domain::TranscriptFrame {
        epoch: "epoch".into(),
        sequence: 1,
        captured_at: "now".into(),
        encoding: "utf8".into(),
        data: "partial\n\u{1b}[32mBuilding\u{1b}[0m\n/Users/example/file\nunfinished".into(),
        gap: false,
    };
    let (text, gap) = watch::project_frames(
        PlainTerminalText::default(),
        std::slice::from_ref(&frame),
        0,
        true,
    );
    assert_eq!(text, "Building\n");
    assert!(gap);
    let missing = crate::domain::TranscriptFrame { gap: true, ..frame };
    assert_eq!(
        watch::project_frames(PlainTerminalText::default(), &[missing], 0, false),
        (String::new(), true)
    );
}

#[test]
fn caught_up_watch_reuses_only_the_exact_idle_gap() -> Result<()> {
    use crate::transcript::{TranscriptSink, SCAN_COUNTS};
    let (root, app, role, _) = server_test_application();
    let directory = &app.paths.transcripts;
    let session = &role.session_id;
    let epoch = &role.transcript_epoch;
    let sink = TranscriptSink::create(directory, session, epoch)?;
    let frame = vec![b'\n'; 32 * 1024];
    for _ in 0..230 {
        sink.append(&frame)?;
    }
    sink.append(b"Start\n\x1b[3")?;
    let cursor = sink.sequence()?;
    let read = |after| watch::output_page(directory, session, epoch, after, false);
    SCAN_COUNTS.set((0, 0, 0));
    let idle = read(cursor)?;
    let baseline = SCAN_COUNTS.get();
    assert_eq!(baseline.0, 1);
    assert!(baseline.1 > 9 * 1024 * 1024 && baseline.2 == 231);
    for _ in 0..3 {
        assert_eq!(read(cursor)?, idle);
        assert_eq!(SCAN_COUNTS.get(), baseline);
    }
    sink.append(b"2mVisible\x1b[0m\n")?;
    let before_visible = SCAN_COUNTS.get();
    assert_eq!(read(cursor)?["text"], "Visible\n");
    assert_eq!(SCAN_COUNTS.get(), before_visible);
    for _ in 0..20 {
        sink.append(&frame)?;
    }
    assert_eq!(read(1)?["gap"], true);
    let last = sink.sequence()?;
    let _ = read(last)?;
    use std::io::Write;
    fs::OpenOptions::new()
        .append(true)
        .open(sink.path()?)?
        .write_all(b"incomplete")?;
    let repaired = read(last)?;
    assert_eq!(repaired["gap"], true);
    assert_eq!(read(last)?, repaired);
    let after_repair = SCAN_COUNTS.get();
    assert_eq!(read(last)?, repaired);
    assert_eq!(SCAN_COUNTS.get(), after_repair);
    let reopened = TranscriptSink::create(directory, session, epoch)?;
    assert_eq!(read(last)?, repaired);
    assert!(SCAN_COUNTS.get().0 > after_repair.0);
    drop((sink, reopened));
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn watch_resumes_at_confirmed_newlines_and_hides_split_values() -> Result<()> {
    let (root, app, role, _) = server_test_application();
    let directory = &app.paths.transcripts;
    let session = &role.session_id;
    let epoch = &role.transcript_epoch;
    let sink = crate::transcript::TranscriptSink::create(directory, session, epoch)?;
    let resume = |after| watch::output_page(directory, session, epoch, after, false);
    sink.append(b"Starting\n")?;
    let cursor = sink.sequence()?;
    sink.append(b"Building\n")?;
    assert_eq!(
        resume(cursor)?,
        json!({"after":cursor+1,"text":"Building\n","gap":false,"more":false})
    );
    sink.append(b"Testing\n")?;
    assert_eq!(
        resume(cursor + 1)?,
        json!({"after":cursor+2,"text":"Testing\n","gap":false,"more":false})
    );
    sink.append(b"password=")?;
    let split = sink.sequence()?;
    sink.append(b"synthetic-value\nFinished\n")?;
    assert_eq!(
        resume(split)?,
        json!({"after":split+1,"text":"Finished\n","gap":true,"more":false})
    );
    sink.append(b"Ready\n\x1b]0;caption\n")?;
    let osc = sink.sequence()?;
    sink.append(b"hidden-title\x07\nDone\n")?;
    assert_eq!(resume(osc)?["text"], "Done\n");
    sink.append(b"Ready\r")?;
    let cr = sink.sequence()?;
    sink.append(b"\nBuilding\r\n")?;
    assert_eq!(
        resume(cr)?,
        json!({"after":cr+1,"text":"Building\n","gap":false,"more":false})
    );
    sink.append(b"Ready\n\x1b[3")?;
    let formatting = sink.sequence()?;
    sink.append(b"2mTesting\x1b[0m\n")?;
    assert_eq!(
        resume(formatting)?,
        json!({"after":formatting+1,"text":"Testing\n","gap":false,"more":false})
    );
    sink.append(b"password=\x1b[3")?;
    let private = sink.sequence()?;
    assert_eq!(resume(private)?["text"], "");
    let scans = crate::transcript::SCAN_COUNTS.get();
    sink.append(b"2msynthetic-value\x1b[0m\nFinished\n")?;
    assert_eq!(resume(private)?["text"], "Finished\n");
    let slow = sink.sequence()?;
    sink.append(b"\xc3")?;
    let partial = resume(slow)?;
    assert_eq!(partial["text"], "");
    assert_eq!(partial["gap"], true);
    sink.append(b"\xa9\r")?;
    assert_eq!(resume(slow + 1)?["text"], "é\n");
    sink.append(b"\npassword=")?;
    assert_eq!(resume(slow + 2)?["text"], "");
    sink.append(b"hidden\nFinal\n")?;
    assert_eq!(resume(slow + 3)?["text"], "Final\n");
    let delayed = resume(slow)?;
    assert_eq!(
        delayed,
        json!({"after":slow+4,"text":"é\nFinal\n","gap":true,"more":false})
    );
    assert_eq!(resume(slow)?, delayed);
    assert_eq!(crate::transcript::SCAN_COUNTS.get(), scans);
    fs::copy(sink.path()?, directory.join("cold.jsonl"))?;
    assert_eq!(
        watch::output_page(directory, "cold", epoch, slow, false)?,
        delayed
    );
    drop(sink);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn watch_keeps_terminal_state_across_pages_and_recent_window() -> Result<()> {
    let (root, app, role, _) = server_test_application();
    let directory = &app.paths.transcripts;
    let session = &role.session_id;
    let epoch = &role.transcript_epoch;
    let sink = crate::transcript::TranscriptSink::create(directory, session, epoch)?;
    sink.append(b"Visible\n\x1bP")?;
    sink.append(b"caption\n")?;
    let cursor = sink.sequence()?;
    // This frame cannot fit beside the opening frames in a 16 KiB page.
    sink.append(&vec![b'x'; 13_000])?;
    for _ in 0..11 {
        sink.append(b"hidden\n")?;
    }
    sink.append(b"hidden-end\x1b\\\nDone\n")?;
    let page = |after| watch::output_page(directory, session, epoch, after, false);
    let first = page(0)?;
    assert_eq!(first["text"], "Visible\n");
    assert_eq!(first["after"], cursor);
    assert_eq!(first["more"], true);
    let second = page(cursor)?;
    assert_eq!(second["text"], "");
    assert_eq!(second["after"], cursor + 1);
    assert_eq!(second["more"], true);
    assert_eq!(page(cursor + 1)?["text"], "Done\n");
    let recent = watch::output_page(directory, session, epoch, 0, true)?;
    assert_eq!(recent["after"], sink.sequence()?);
    assert_eq!(recent["text"], "Done\n");
    assert_eq!(recent["gap"], true);
    drop(sink);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn watch_withholds_unknown_control_after_retention_gap_until_terminated() -> Result<()> {
    let (root, app, role, other) = server_test_application();
    let directory = &app.paths.transcripts;
    for (binding, lost, kept) in [
        (
            &role,
            b"\x1b]0;".as_slice(),
            b"hidden\nstill-hidden\n".as_slice(),
        ),
        (
            &other,
            b"\x1bP\xc3".as_slice(),
            b"\x9c\nhidden-title\n".as_slice(),
        ),
    ] {
        let session = &binding.session_id;
        let epoch = &binding.transcript_epoch;
        let sink = crate::transcript::TranscriptSink::create(directory, session, epoch)?;
        sink.append(lost)?;
        sink.append(kept)?;
        sink.append(b"title\x1b\\\nBack\n")?;
        let path = sink.path()?;
        drop(sink);
        let bytes = fs::read(&path)?;
        let retained = bytes.splitn(2, |b| *b == b'\n').nth(1).unwrap();
        fs::write(path, retained)?;
        for after in [0, 1, 2] {
            let page = watch::output_page(directory, session, epoch, after, false)?;
            assert_eq!(page["text"], "Back\n");
            assert_eq!(page["gap"], true);
        }
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn watch_skips_continuations_across_frames_after_a_missing_frame() -> Result<()> {
    let (root, app, role, _) = server_test_application();
    let directory = &app.paths.transcripts;
    let session = &role.session_id;
    let epoch = &role.transcript_epoch;
    let sink = crate::transcript::TranscriptSink::create(directory, session, epoch)?;
    sink.append(b"Ready\n")?;
    sink.append(b"\x1bP\xf0")?;
    sink.append(b"\x9f\x98")?;
    sink.append(b"\x9c\nhidden-title\n")?;
    sink.append(b"\x1b\\\nBack\n")?;
    let path = sink.path()?;
    drop(sink);
    let bytes = fs::read(&path)?;
    let mut records = bytes.split_inclusive(|b| *b == b'\n');
    let mut retained = records.next().unwrap().to_vec();
    records.next().unwrap();
    for record in records {
        retained.extend_from_slice(record);
    }
    fs::write(path, retained)?;
    for after in 0..=4 {
        let page = watch::output_page(directory, session, epoch, after, false)?;
        let expected = if after == 0 {
            "Ready\nBack\n"
        } else {
            "Back\n"
        };
        assert_eq!(page["text"], expected, "cursor {after}");
        assert_eq!(page["gap"], true);
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn only_the_effective_live_role_can_be_selected() -> Result<()> {
    let (root, app, manager, other) = server_test_application();
    effective(&app, &manager)?;
    let db = app.store.lock()?;
    assert_eq!(watch::active(&db, "task", &live(&manager)?)?.len(), 1);
    assert!(watch::active(&db, "task", &live(&other)?)?.is_empty());
    assert!(watch::active(&db, "other", &live(&manager)?)?.is_empty());
    db.execute("UPDATE sessions SET transcript_epoch='changed'", [])?;
    assert!(watch::active(&db, "task", &live(&manager)?)?.is_empty());
    drop(db);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn review_filters_private_content_and_rejects_unrelated_tasks() -> Result<()> {
    let (root, app, role, _) = server_test_application();
    let mut scope = scope();
    scope.config.features.push(Feature::Review);
    let db = app.store.lock()?;
    db.execute("INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at)
        VALUES('report','op',?1,?2,'blocked',?3,'[]','{}','2026-01-01T00:00:00Z')",
        params![role.session_id,role.role_generation_id,"Waiting\n/Users/example/test\nsecret=hidden\n<script>"])?;
    db.execute(
        "UPDATE tasks SET acceptance_criteria_json='[\"Review changes\"]'",
        [],
    )?;
    let document = Uuid::new_v4().to_string();
    let body = b"Saved report\nhttps://example.invalid/image\n";
    let digest = hex::encode(Sha256::digest(body));
    db.execute("INSERT INTO task_report_documents(id,project_id,task_id,result_id,epoch,path,relative,sha256,content)
        VALUES(?1,'project','task','report',?2,'/private/example.md','example.md',?3,?4)",
        params![document,role.transcript_epoch,digest,body.as_slice()])?;
    db.execute("INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,created_at,suite_name,exit_code)
        VALUES('run','attempt','old','hidden','[]','hidden','finished','now','Test',0)",[])?;
    drop(db);
    let read = |project: &str, kind: &str| {
        dispatch(
            &app,
            &scope,
            &|| Ok(()),
            serde_json::from_value(json!({
                "mode":"read","target":{"kind":"task","task":"task"},"project":project,
                "body":{"feature":"review","payload":{"kind":kind,"offset":0}}
            }))?,
        )
    };
    let data = read("project", "reports")?;
    assert_eq!(
        data["value"]["items"][0]["text"],
        "Waiting\n[Content hidden]\n[Content hidden]\n[Content hidden]"
    );
    assert_eq!(data["value"]["items"][0]["name"], "example.md");
    assert!(!data.to_string().contains("/private/"));
    let open = |digest: &str| {
        dispatch(
            &app,
            &scope,
            &|| Ok(()),
            serde_json::from_value(json!({
                "mode":"read","target":{"kind":"task","task":"task"},"project":"project",
                "body":{"feature":"review","payload":{"kind":"document","id":document,"digest":digest,"offset":0}}
            }))?,
        )
    };
    let saved = open(&digest)?;
    assert_eq!(saved["value"]["items"][0]["text"], "Saved report");
    assert_eq!(saved["value"]["items"][1]["text"], HIDDEN);
    assert_eq!(
        failure(open(&"0".repeat(64)).unwrap_err()),
        Failure::Replaced
    );
    assert_eq!(
        failure(read("other", "reports").unwrap_err()),
        Failure::Unauthorized
    );
    let checks = read("project", "checks")?;
    assert_eq!(checks["value"]["items"][0]["text"], "Review changes");
    assert_eq!(checks["value"]["items"][1]["stale"], true);
    assert!(!visible_path(".env") && !visible_path("keys/id_rsa") && !visible_path("../file"));
    assert!(
        serde_json::from_value::<Request>(json!({"kind":"lines","path":"file","offset":0}))
            .is_err()
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn feedback_stays_on_one_publication_even_when_the_snapshot_is_reused() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut scope = scope();
    scope
        .config
        .features
        .extend([Feature::Review, Feature::Feedback]);
    let baseline = Uuid::new_v4().to_string();
    let snapshot = Uuid::new_v4().to_string();
    let db = app.store.lock()?;
    db.execute_batch("INSERT INTO task_workflow_selections(task_id,family,selection_revision,selection_hash,admission_state,created_at,updated_at,workspace_mode)
        VALUES('task','trip',1,'selection','draft','now','now','main_checkout');")?;
    db.execute("INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
        VALUES('w','attempt','server-boundary-project','unused','base','base',?1,'ready','now','now')",
        [json!({"workspace_mode":"main_checkout","baseline_snapshot_id":baseline}).to_string()])?;
    let dir = app.paths.artifacts.join("snapshots").join(&snapshot);
    fs::create_dir_all(&dir)?;
    let mut manifest = SnapshotManifest {
        schema: 2,
        original_base: "base".into(),
        snapshot_base: "base".into(),
        candidate_head: "base".into(),
        repository_identity: "server-boundary-project".into(),
        entries: vec![],
        total_bytes: 0,
        baseline_snapshot_id: None,
        task_changed_paths: vec![],
    };
    let save = |manifest: &SnapshotManifest, id: &str, kind: &str| -> Result<()> {
        db.execute("INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at,original_base,candidate_head,workspace_id,workspace_hash)
            VALUES(?1,'attempt',?2,'base',?3,?4,1,'now','base','base','w',?3)",
            params![id,kind,json_hash(manifest)?,serde_json::to_string(manifest)?])?;
        Ok(())
    };
    save(&manifest, &baseline, "baseline")?;
    manifest.baseline_snapshot_id = Some(baseline);
    let large = "x".repeat(524_289);
    for (name, bytes) in [
        ("answer", "one\ntwo\n"),
        ("binary", "a\0b"),
        ("large", large.as_str()),
    ] {
        let path = dir.join(name);
        fs::write(&path, bytes)?;
        let size = bytes.len() as u64;
        manifest.entries.push(SnapshotEntry {
            path: name.into(),
            kind: "file".into(),
            hash: Some(hex::encode(Sha256::digest(bytes.as_bytes()))),
            mode: fs::metadata(path)?.permissions().mode(),
            bytes: size,
            deleted: false,
            symlink_target: None,
        });
        manifest.total_bytes += size;
        manifest.task_changed_paths.push(name.into());
    }
    save(&manifest, &snapshot, "candidate")?;
    db.execute(
        "UPDATE attempts SET candidate_hash=?1",
        [json_hash(&manifest)?],
    )?;
    db.execute("INSERT INTO freeze_intents(id,attempt_id,kind,state,result_snapshot_id,created_at,updated_at)
        VALUES('first','attempt','candidate','complete',?1,'now','now')",[&snapshot])?;
    drop(db);
    let read = |feature: &str, payload: Value| {
        dispatch(
            &app,
            &scope,
            &|| Ok(()),
            serde_json::from_value(json!({
                "mode":"read","target":{"kind":"task","task":"task"},"project":"project","body":{"feature":feature,"payload":payload}
            }))?,
        )
    };
    let files = || {
        read(
            "review",
            json!({"kind":"files","revision":"","prior":"","search":"","offset":0}),
        )
    };
    let listing = files()?;
    let entries = &listing["value"]["items"];
    assert_eq!(entries[1]["preview"], "binary");
    assert_eq!(entries[2]["preview"], "too_large");
    let file = &entries[0]["file"];
    let mut feedback_only = scope.clone();
    feedback_only
        .config
        .features
        .retain(|f| *f != Feature::Review);
    let denied = dispatch(
        &app,
        &feedback_only,
        &|| Ok(()),
        serde_json::from_value(json!({
            "mode":"read","target":{"kind":"task","task":"task"},"project":"project",
            "body":{"feature":"feedback","payload":{"kind":"lines","file":file,"offset":0}}
        }))?,
    );
    assert_eq!(failure(denied.unwrap_err()), Failure::Unauthorized);
    let lines = read("feedback", json!({"kind":"lines","file":file,"offset":0}))?;
    assert_eq!(lines["value"]["lines"][1]["right"], "two");
    let write = |last: u64| {
        let intent = intent(
            &scope,
            Feature::Feedback,
            Target::Task {
                task: "task".into(),
            },
        )?;
        handle(
            &call(&app, &scope, &intent),
            Request::Comment {
                file: serde_json::from_value(file.clone())?,
                range: LineRange {
                    side: LineSide::New,
                    first: 1,
                    last,
                    hunk: "1".into(),
                },
                text: "Review both lines".into(),
            },
        )
    };
    assert_eq!(failure(write(3).unwrap_err()), Failure::Replaced);
    assert_eq!(write(2)?["state"], "APPLIED");
    let history = |file: &Value| {
        read(
            "feedback",
            json!({"kind":"comments","file":file,"offset":0}),
        )
    };
    assert_eq!(
        history(file)?["value"]["items"][0]["text"],
        "Review both lines"
    );
    app.store.lock()?.execute("INSERT INTO freeze_intents(id,attempt_id,kind,state,result_snapshot_id,created_at,updated_at)
        VALUES('second','attempt','candidate','complete',?1,'now','now')",[&snapshot])?;
    assert_eq!(failure(write(2).unwrap_err()), Failure::Replaced);
    let next = files()?;
    assert_eq!(
        history(&next["value"]["items"][0]["file"])?["value"]["items"],
        json!([])
    );
    let body: String =
        app.store
            .lock()?
            .query_row("SELECT body FROM task_comments", [], |row| row.get(0))?;
    assert!(body.contains("answer · New lines 1–2"));
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn accepted_trip_feedback_uses_the_sealed_parent_and_the_accepted_copy() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut scope = scope();
    scope
        .config
        .features
        .extend([Feature::Review, Feature::Feedback]);
    let prior = Uuid::new_v4().to_string();
    let candidate = Uuid::new_v4().to_string();
    let accepted = Uuid::new_v4().to_string();
    let db = app.store.lock()?;
    db.execute_batch(
        "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
           VALUES('w','attempt','server-boundary-project','unused','base','second','{}','ready','now','now');
         INSERT INTO task_branch_owners(attempt_id,task_id,workspace_id,branch,head,generation,state)
           VALUES('attempt','task','w','task-branch','second','generation','owned');
         UPDATE tasks SET lifecycle='done' WHERE id='task';"
    )?;
    for (id, parent, head, text) in [
        (&prior, "base", "first", "old\n"),
        (&candidate, "first", "second", "new\n"),
    ] {
        // Only the accepted copy has bytes for the second round.
        let dir = app
            .paths
            .artifacts
            .join("snapshots")
            .join(if id == &candidate { &accepted } else { id });
        fs::create_dir_all(&dir)?;
        let path = dir.join("answer");
        fs::write(&path, text)?;
        let manifest = SnapshotManifest {
            schema: 2,
            original_base: "base".into(),
            candidate_head: head.into(),
            snapshot_base: head.into(),
            repository_identity: "server-boundary-project".into(),
            baseline_snapshot_id: None,
            task_changed_paths: vec![],
            total_bytes: text.len() as u64,
            entries: vec![SnapshotEntry {
                path: "answer".into(),
                kind: "file".into(),
                bytes: text.len() as u64,
                mode: fs::metadata(path)?.permissions().mode(),
                deleted: false,
                hash: Some(hex::encode(Sha256::digest(text.as_bytes()))),
                symlink_target: None,
            }],
        };
        let hash = json_hash(&manifest)?;
        db.execute("INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,
            created_at,original_base,candidate_head,workspace_id,workspace_hash)
            VALUES(?1,'attempt','candidate',?2,?3,?4,1,'now','base',?2,'w',?3)",
            params![id,head,hash,serde_json::to_string(&manifest)?])?;
        db.execute("INSERT INTO freeze_intents(id,attempt_id,kind,state,result_snapshot_id,created_at,updated_at)
            VALUES(?1,'attempt','candidate','complete',?2,'now','now')",params![head,id])?;
        db.execute("INSERT INTO local_review_rounds(freeze_id,attempt_id,draft_id,draft_json,parent,proof,
            snapshot_id,candidate_hash,commit_oid,changed) VALUES(?1,'attempt',?1,'{}',?2,'proof',?3,?4,?1,1)",
            params![head,parent,id,hash])?;
    }
    db.execute("INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,
        created_at,original_base,candidate_head,workspace_id,workspace_hash)
        SELECT ?1,attempt_id,'accepted',snapshot_base,manifest_hash,manifest_json,complete,
        created_at,original_base,candidate_head,workspace_id,workspace_hash FROM snapshots WHERE id=?2",
        params![accepted,candidate])?;
    db.execute(
        "UPDATE attempts SET candidate_hash=(SELECT manifest_hash FROM snapshots WHERE id=?1),
        accepted_snapshot_id=?1,status='done',human_acceptance_at='now' WHERE id='attempt'",
        [&accepted],
    )?;
    drop(db);
    let read = |feature: &str, payload: Value| {
        dispatch(
            &app,
            &scope,
            &|| Ok(()),
            serde_json::from_value(json!({
                "mode":"read","target":{"kind":"task","task":"task"},"project":"project","body":{"feature":feature,"payload":payload}
            }))?,
        )
    };
    let listing = read(
        "review",
        json!({"kind":"files","revision":"","prior":prior,"search":"","offset":0}),
    )?;
    let file = &listing["value"]["items"][0]["file"];
    let lines = read("feedback", json!({"kind":"lines","file":file,"offset":0}))?;
    assert_eq!(lines["value"]["lines"][0]["left"], "old");
    assert_eq!(lines["value"]["lines"][0]["right"], "new");
    let write = intent(
        &scope,
        Feature::Feedback,
        Target::Task {
            task: "task".into(),
        },
    )?;
    let submit = || {
        handle(
            &call(&app, &scope, &write),
            Request::Comment {
                file: serde_json::from_value(file.clone())?,
                range: LineRange {
                    side: LineSide::Old,
                    first: 1,
                    last: 1,
                    hunk: "1".into(),
                },
                text: "Keep this line".into(),
            },
        )
    };
    let receipt = submit()?;
    assert_eq!(receipt["state"], "APPLIED");
    let history = read(
        "feedback",
        json!({"kind":"comments","file":file,"offset":0}),
    )?;
    assert_eq!(history["value"]["items"][0]["text"], "Keep this line");
    let detail = comparison::detail(
        &call(&app, &scope, &write),
        "task",
        &serde_json::from_value(file.clone())?,
    )?;
    let blocked = |error: anyhow::Error| {
        assert_eq!(error.downcast_ref::<Failure>(), Some(&Failure::Blocked));
    };
    for source in ["index", "working"] {
        let parent = "a".repeat(40);
        let plan = json!({"branch":"main","base":parent,"checkout":{},"policy":"policy",
            "inputs":{},"copies":[],"commands":[],"input":{"parent":parent,"commit":"b".repeat(40),
            "tree":"c".repeat(40),"time":1,"files":[{"path":"answer","source":source,
            "status":"modified","mode":"100644","bytes":4,"digest":hex::encode(Sha256::digest(b"old\n")),"identity":"saved"}]}});
        {
            let db = app.store.lock()?;
            db.execute("INSERT INTO task_workspace_plans(task_id,branch,reviewed_base,review_json,explicit_review,reserved_base)
                VALUES('task','main',?1,?2,1,?3)", params![parent,plan.to_string(),"b".repeat(40)])?;
            assert!(crate::workspace::reservation::input(&db, "task")?.is_some());
            blocked(detail.verify(&db, "task").unwrap_err());
        }
        for previous in ["", prior.as_str()] {
            blocked(
                read(
                    "review",
                    json!({"kind":"files","revision":"","prior":previous,"search":"","offset":0}),
                )
                .unwrap_err(),
            );
        }
        for feature in ["review", "feedback"] {
            blocked(read(feature, json!({"kind":"lines","file":file,"offset":0})).unwrap_err());
        }
        blocked(
            read(
                "feedback",
                json!({"kind":"comments","file":file,"offset":0}),
            )
            .unwrap_err(),
        );
        blocked(submit().unwrap_err());
        app.store
            .lock()?
            .execute("DELETE FROM task_workspace_plans WHERE task_id='task'", [])?;
    }
    app.store.lock()?.execute(
        "UPDATE freeze_intents SET state='abandoned' WHERE id='first'",
        [],
    )?;
    assert_eq!(
        failure(read("review", json!({"kind":"lines","file":file,"offset":0})).unwrap_err()),
        Failure::Replaced
    );
    fs::remove_dir_all(root)?;
    Ok(())
}
