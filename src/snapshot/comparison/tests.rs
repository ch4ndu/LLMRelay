use super::*;
use crate::snapshot::{capture, gitlink_tests::git, task_changed_paths, write_manifest};
use axum::http::StatusCode;
use std::{fs, os::unix::fs::symlink};

#[test]
fn snapshot_diff_single_agent_uses_frozen_bytes_and_rejects_stale_bindings() -> Result<()> {
    snapshot_diff(Fixture::SingleAgent)
}

#[test]
fn snapshot_diff_accepted_trip_uses_original_main_checkout_baseline() -> Result<()> {
    snapshot_diff(Fixture::Main)
}

#[test]
fn snapshot_diff_trip_distinguishes_prepared_files_from_task_changes() -> Result<()> {
    snapshot_diff(Fixture::IsolatedTrip)
}

#[test]
fn accepted_trip_patch_applies_to_a_clean_copy_of_the_reviewed_base() -> Result<()> {
    snapshot_diff(Fixture::AcceptedText)
}

#[test]
fn accepted_single_agent_patch_uses_the_frozen_candidate() -> Result<()> {
    snapshot_diff(Fixture::SingleText)
}

#[test]
fn accepted_files_cover_large_binary_links_modes_deletions_and_setup() -> Result<()> {
    snapshot_diff(Fixture::AcceptedMixed)
}

#[test]
fn saved_paths_only_reserve_snapshot_metadata_at_the_root() {
    for path in [
        ".agentpane-snapshot-meta",
        ".agentpane-snapshot-meta/manifest.json",
        "nested/.GiT/config",
        "nested/.git",
        "nested/../file",
        "/absolute",
        "nested//name",
        "nested/file\0",
    ] {
        assert!(!valid_saved_path(path), "{path:?}");
    }
    assert!(valid_saved_path("docs/.agentpane-snapshot-meta"));
    assert!(valid_saved_path("module/.agentpane-snapshot-meta/index"));
}

enum Fixture {
    Main,
    SingleAgent,
    IsolatedTrip,
    AcceptedText,
    SingleText,
    AcceptedMixed,
}

fn snapshot_diff(fixture: Fixture) -> Result<()> {
    let main = matches!(fixture, Fixture::Main);
    let isolated_trip = matches!(fixture, Fixture::IsolatedTrip);
    let mixed = matches!(fixture, Fixture::AcceptedMixed);
    let text = matches!(fixture, Fixture::AcceptedText | Fixture::SingleText);
    let single = matches!(fixture, Fixture::SingleAgent | Fixture::SingleText);
    let (root, app, session, _) = crate::server::web_operation_tests::server_test_application();
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("docs"))?;
    git(&repo, &["init", "-q"]);
    for key in ["user.name", "user.email"] {
        git(
            &repo,
            &[
                "config",
                key,
                &git(Path::new(env!("CARGO_MANIFEST_DIR")), &["config", key]),
            ],
        );
    }
    for n in 0..101 {
        fs::write(repo.join(format!("a{n}")), b"unchanged")?;
    }
    let answer = repo.join("docs/answer");
    if text {
        fs::write(&answer, "unrelated line\n1\n2\n3\nbase\r\n5\n6\n7\n8")?;
        fs::write(repo.join("removed"), "gone")?;
        fs::write(repo.join("empty removal"), "")?;
    } else {
        fs::write(&answer, "base\n")?;
    }
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "Seed comparison fixture"]);
    let source = workspace::inspect(&repo)?;
    let snapshots = app.paths.artifacts.join("snapshots");
    let id = uuid::Uuid::new_v4().to_string();
    let before = uuid::Uuid::new_v4().to_string();
    let save = |key: &str,
                kind: &str,
                attempt: &str,
                manifest: &SnapshotManifest,
                hash: &str|
     -> Result<()> {
        app.store.lock()?.execute(
            "INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,
                 created_at,original_base,candidate_head,workspace_id,workspace_hash)
             VALUES(?1,?2,?3,?4,?5,?6,1,'now',?7,?4,?8,?5)",
            params![key,attempt,kind,manifest.candidate_head,hash,serde_json::to_string(manifest)?,
                    source.head,attempt])?;
        Ok(())
    };
    let mut policy = json!({});
    let baseline = if main {
        fs::write(&answer, "local edits\n")?;
        fs::write(repo.join("notes"), "original notes")?;
        fs::write(repo.join("unrelated"), "already here")?;
        let (original, hash) = capture(&source, &repo, &snapshots.join(&before))?;
        app.store.lock()?.execute_batch(
            "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
               VALUES('prior','task','prior','done','base',1,'done','2025-01-01','2025-01-01');
             INSERT INTO task_workflow_selections(task_id,family,selection_revision,selection_hash,admission_state,created_at,updated_at,workspace_mode)
               VALUES('task','trip',1,'selection','draft','now','now','main_checkout');"
        )?;
        app.store.lock()?.execute(
            "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
             VALUES('prior','prior',?1,?2,?3,?3,'{}','released','then','then')",
            params![source.identity, repo.to_str(), source.head],
        )?;
        save(&before, "baseline", "prior", &original, &hash)?;
        policy = json!({"workspace_mode":"main_checkout","baseline_snapshot_id":before});
        fs::remove_file(repo.join("notes"))?;
        Some(original)
    } else {
        None
    };
    if !matches!(fixture, Fixture::SingleText) {
        fs::write(repo.join("empty"), "")?;
    }
    if text {
        fs::write(&answer, "unrelated line\n1\n2\n3\ndone\r\n5\n6\n7\n8")?;
        fs::write(repo.join("new \"file\""), "一\r\ntwo")?;
        fs::write(repo.join("empty addition"), "")?;
        fs::remove_file(repo.join("removed"))?;
        fs::remove_file(repo.join("empty removal"))?;
    } else {
        fs::write(&answer, "done\n")?;
        symlink("docs/answer", repo.join("link"))?;
        fs::write(repo.join("binary"), b"bad\0data")?;
        fs::File::create(repo.join("large"))?.set_len(TEXT_LIMIT + 1)?;
    }
    if mixed {
        fs::remove_file(repo.join("a1"))?;
        fs::write(repo.join("transient"), "never in the starting commit")?;
        git(&repo, &["add", "transient"]);
        fs::remove_file(repo.join("transient"))?;
        fs::write(repo.join("docs/.agentpane-snapshot-meta"), "nested file")?;
        fs::create_dir_all(repo.join("module/.agentpane-snapshot-meta"))?;
        fs::write(
            repo.join("module/.agentpane-snapshot-meta/index"),
            "nested directory",
        )?;
        fs::File::create(repo.join("large"))?.set_len(crate::snapshot::FILE_LIMIT)?;
    }
    if isolated_trip || mixed {
        use std::os::unix::fs::PermissionsExt;
        fs::write(repo.join("executable"), b"")?;
        fs::set_permissions(repo.join("executable"), fs::Permissions::from_mode(0o755))?;
    }
    if isolated_trip || mixed || matches!(fixture, Fixture::AcceptedText) {
        let hash = hex::encode(Sha256::digest(b""));
        let profiles = ["manager", "explorer", "plan_reviewer", "implementer", "code_reviewer", "final_verifier"]
            .map(|role| json!({
                "role":role,"settings_revision":1,"profile":{},"source":"project_default",
                "profile_hash":hash,"project_config_revision_id":"config","project_configuration_hash":hash,
                "adapter":"codex","adapter_hash":hash,"capability_id":role,"capability_key":hash,"capability_proof_hash":hash
            }));
        policy = json!({
            "kind":"activated_project","workflow_id":crate::trip::WORKFLOW_ID,
            "upstream_source_hash":crate::trip::source_hash(),"overlay_hash":crate::trip::overlay_hash(),
            "manifest_hash":hash,"task_profiles":profiles,"base_project_configuration_distinct":true,
            "files":{"empty":hash, "executable":hash, "binary":hash, "link":hash}
        });
    }
    let destination = snapshots.join(&id);
    let (mut candidate, _) = capture(&source, &repo, &destination)?;
    if let Some(original) = &baseline {
        candidate.baseline_snapshot_id = Some(before.clone());
        candidate.task_changed_paths = task_changed_paths(original, &candidate)?;
    }
    let hash = write_manifest(&candidate, &destination)?;
    {
        let db = app.store.lock()?;
        db.execute(
            "UPDATE projects SET repository_path=?1,repository_identity=?2,base_revision=?3",
            params![repo.to_str(), source.identity, source.head],
        )?;
        db.execute("UPDATE attempts SET base_revision=?1,candidate_hash=?2,accepted_snapshot_id=?3 WHERE id='attempt'",
            params![source.head,hash,(!isolated_trip).then_some(&id)])?;
        db.execute("INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
                    VALUES('attempt','attempt',?1,?2,?3,?3,?4,'ready','now','now')",
            params![source.identity,repo.to_str(),source.head,policy.to_string()])?;
    }
    save(
        &id,
        if main || mixed || matches!(fixture, Fixture::AcceptedText) {
            "accepted"
        } else {
            "candidate"
        },
        "attempt",
        &candidate,
        &hash,
    )?;
    if single {
        let db = app.store.lock()?;
        let (definition, definition_hash) =
            crate::workflow::ensure_single_agent_definition(&db, "now")?;
        db.execute("INSERT INTO workflow_run_bindings(attempt_id,family,definition_id,definition_hash,definition_state,evaluator_revision,selection_hash,scope_hash,created_at)
                    VALUES('attempt','single_agent',?1,?2,'available',1,'selection','scope','now')",
            params![definition,definition_hash])?;
        db.execute("INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at)
                    VALUES('report','operation',?1,?2,'result_ready','done','[]','{}','now')",
            params![session.session_id,session.role_generation_id])?;
        db.execute("INSERT INTO workflow_result_bindings(id,attempt_id,role_result_id,role_generation_id,session_id,transcript_epoch,snapshot_id,candidate_hash,criteria_hash,evidence_hash,profile_binding_hash,selected_check_revision,state,created_at,updated_at)
                    VALUES('result','attempt','report',?1,?2,?3,?4,?5,'criteria','evidence','profile',0,'accepted','now','now')",
            params![session.role_generation_id,session.session_id,session.transcript_epoch,id,hash])?;
    }
    let lesson = LessonTarget {
        source: crate::ledger::LessonSource {
            project_id: "project".into(),
            task_id: "task".into(),
            attempt_id: "attempt".into(),
            entry_id: "assessment".into(),
            result_id: "report".into(),
            session_id: session.session_id.clone(),
            role_generation_id: session.role_generation_id.clone(),
            transcript_epoch: session.transcript_epoch.clone(),
            path: "docs/answer".into(),
            check_id: "check".into(),
            selected_revision: 0,
        },
        snapshot_id: id.clone(),
        candidate_hash: hash.clone(),
    };
    if text || main {
        if single {
            app.store.lock()?.execute_batch(
                "UPDATE workflow_result_bindings SET state='awaiting_human';
                 UPDATE attempts SET accepted_snapshot_id=NULL WHERE id='attempt';",
            )?;
        }
        let prepare =
            |target: &LessonTarget| prepare_lesson_file(&app.store, target, lesson_deadline());
        let proof = prepare(&lesson)?.context("Missing reviewed file")?;
        assert!(lesson_file_matches(
            &repo,
            &lesson.source.path,
            &proof,
            lesson_deadline(),
            lesson_root_id(&repo, lesson_deadline())?,
        )?);
        assert!(prepare_lesson_file(&app.store, &lesson, Instant::now()).is_err());
        let mut other = lesson.clone();
        other.source.path = if main { "unrelated" } else { "a1" }.into();
        assert_eq!(prepare(&other)?, None);
        if single {
            other = lesson.clone();
            other.source.result_id = "older-report".into();
            assert_eq!(prepare(&other)?, None);
            app.store.lock()?.execute(
                "UPDATE attempts SET accepted_snapshot_id=?1 WHERE id='attempt'",
                [&id],
            )?;
            app.store
                .lock()?
                .execute("UPDATE workflow_result_bindings SET state='accepted'", [])?;
        } else if text {
            other.source.path = "empty".into();
            assert_eq!(prepare(&other)?, None, "Prepared setup file");
        }
    }
    fs::write(&answer, "later edit\n")?;
    git(&repo, &["commit", "-qam", "Change checkout after freeze"]);
    let args =
        json!({"task_id":"task","attempt_id":"attempt","snapshot_id":id,"candidate_hash":hash});
    let post = |path: &str, body: Value| {
        crate::server::desktop::dispatch(
            &app,
            &[],
            crate::control::DesktopRequest {
                incarnation: app.service_boot_id().into(),
                method: "POST".into(),
                path: path.into(),
                body,
            },
        )
        .status()
    };
    let send = |body| post("/api/snapshot-diff", body);
    assert_eq!(send(args.clone()), StatusCode::OK);
    let mut invalid = args.clone();
    invalid["path"] = json!("../private");
    let patch = |body| post("/api/accepted-patch", body);
    assert_eq!(patch(invalid.clone()), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(send(invalid), StatusCode::UNPROCESSABLE_ENTITY);
    let mut partial = args.clone();
    partial["index"] = json!(1);
    assert_eq!(patch(partial), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(patch(args.clone()), StatusCode::CONFLICT);
    let files = |body| post("/api/accepted-files", body);
    assert_eq!(files(args.clone()), StatusCode::UNPROCESSABLE_ENTITY);
    let mut page = args.clone();
    page["index"] = json!(0);
    page["project_id"] = json!("project");
    assert_eq!(files(page.clone()), StatusCode::CONFLICT);
    app.store.lock()?.execute_batch(
        "UPDATE tasks SET lifecycle='done' WHERE id='task';
         UPDATE attempts SET status='done',human_acceptance_at='now' WHERE id='attempt';",
    )?;
    if main || isolated_trip {
        if main {
            assert_eq!(lesson_delivery(&*app.store.lock()?, &lesson)?, Some(None));
        }
        assert_eq!(patch(args.clone()), StatusCode::CONFLICT);
        assert_eq!(files(page), StatusCode::CONFLICT);
    } else {
        assert_eq!(patch(args.clone()), StatusCode::OK);
        assert_eq!(files(page.clone()), StatusCode::OK);
        for key in [
            "project_id",
            "task_id",
            "attempt_id",
            "snapshot_id",
            "candidate_hash",
        ] {
            let mut stale = page.clone();
            stale[key] = json!("different");
            assert_eq!(files(stale), StatusCode::CONFLICT);
        }
        if mixed {
            assert!(candidate
                .entries
                .iter()
                .any(|e| e.deleted && e.path == "transient"));
            let comparison = read(
                &app.store,
                &app.paths.artifacts,
                serde_json::from_value(args)?,
                View::Comparison,
            )?;
            let changes = comparison["files"].as_array().context("Missing changes")?;
            let deletions: Vec<_> = changes
                .iter()
                .filter(|item| item["status"] == "deleted")
                .map(|item| &item["path"])
                .collect();
            assert_eq!(deletions, ["a1"]);
            for path in [
                "docs/.agentpane-snapshot-meta",
                "module/.agentpane-snapshot-meta/index",
            ] {
                assert!(changes.iter().any(|item| item["path"] == path));
            }
            verify_accepted_files(&app.store, &app.paths.artifacts, page.clone(), &candidate)?;
            fs::write(destination.join("a0"), "tampered!")?;
            assert_eq!(files(page), StatusCode::CONFLICT);
            drop(app);
            fs::remove_dir_all(root)?;
            return Ok(());
        }
        for key in ["task_id", "attempt_id", "snapshot_id", "candidate_hash"] {
            let mut stale = args.clone();
            stale[key] = json!("different");
            assert_eq!(patch(stale), StatusCode::CONFLICT);
        }
        let exported = read(
            &app.store,
            &app.paths.artifacts,
            serde_json::from_value(args.clone())?,
            View::AcceptedPatch,
        )?;
        if text {
            verify_roundtrip(&root, &candidate, &exported, if single { 5 } else { 6 })?;
            assert_eq!(fs::read_to_string(&answer)?, "later edit\n");
            verify_native_delivery(&app.store, &root, &candidate, page.clone(), &lesson)?;
            if single {
                app.store.lock()?.execute(
                    "UPDATE workflow_result_bindings SET state='awaiting_human'",
                    [],
                )?;
                assert_eq!(patch(args.clone()), StatusCode::CONFLICT);
                assert_eq!(files(page), StatusCode::CONFLICT);
                app.store
                    .lock()?
                    .execute("UPDATE workflow_result_bindings SET state='accepted'", [])?;
            }
            fs::write(destination.join("docs/answer"), "tampered\n")?;
            assert_eq!(patch(args), StatusCode::CONFLICT);
            drop(app);
            fs::remove_dir_all(root)?;
            return Ok(());
        }
        assert_eq!(exported["kind"], "blocked");
        assert_eq!(exported["reason"], "unsupported_files");
        assert!(exported.get("patch_base64").is_none());
        assert_eq!(
            exported["files"],
            json!([
                {"path":"binary","reason":"binary"},
                {"path":"large","reason":"too_large"},
                {"path":"link","reason":"link"}
            ])
        );
    }
    let get = |args: Value| {
        read(
            &app.store,
            &app.paths.artifacts,
            serde_json::from_value(args)?,
            View::Comparison,
        )
    };
    let list = get(args.clone())?;
    assert_eq!(list.get("index"), Some(&Value::Null));
    assert!(list["review_snapshot_id"].is_null());
    let mut unknown = args.clone();
    unknown["review_snapshot_id"] = json!(before);
    assert_eq!(send(unknown.clone()), StatusCode::CONFLICT);
    assert_eq!(patch(unknown), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        list["baseline"],
        if main {
            before.as_str()
        } else {
            source.head.as_str()
        }
    );
    let files = list["files"].as_array().context("Expected changed files")?;
    assert_eq!(files.len(), if main || isolated_trip { 6 } else { 5 });
    assert!(list.get("content").is_none());
    let change = |path: &str| {
        files
            .iter()
            .find(|file| file["path"] == path)
            .with_context(|| format!("Missing change for {path}"))
    };
    let selected = |path: &str| -> Result<Value> {
        let file = change(path)?;
        let mut request = args.clone();
        request["index"] = file["index"].clone();
        let reply = get(request)?;
        assert_eq!(&reply["file"], file);
        Ok(reply["content"].clone())
    };
    assert_eq!(
        selected("docs/answer")?,
        json!({"kind":"text","before":if main {"local edits\n"} else {"base\n"},"after":"done\n"})
    );
    assert_eq!(selected("link")?["after"], "docs/answer");
    assert_eq!(selected("empty")?["after"], "");
    assert_eq!(selected("large")?, json!({"kind":"too_large"}));
    assert_eq!(selected("binary")?, json!({"kind":"binary"}));
    assert_eq!(change("binary")?["preview_kind"], "binary");
    assert_eq!(change("large")?["preview_kind"], "too_large");
    assert_eq!(change("docs/answer")?["preview_kind"], "text");
    assert_eq!(change("link")?["preview_kind"], "text");
    if isolated_trip {
        assert_eq!(change("empty")?["setup"], "unchanged");
        for path in ["binary", "executable", "link"] {
            assert_eq!(change(path)?["setup"], "review");
        }
        assert!(change("docs/answer")?["setup"].is_null());
        for (key, value) in [
            ("guidance_reauthorizations", json!([{}])),
            ("workflow_id", json!("unrecognized")),
        ] {
            let mut changed = policy.clone();
            changed[key] = value;
            app.store.lock()?.execute(
                "UPDATE workspaces SET policy_json=?1 WHERE id='attempt'",
                params![changed.to_string()],
            )?;
            let comparison = get(args.clone())?;
            let rows = comparison["files"].as_array().context("Missing changes")?;
            assert_eq!(rows.len(), files.len());
            assert!(rows.iter().all(|item| item["setup"] != "unchanged"));
        }
        app.store.lock()?.execute(
            "UPDATE workspaces SET policy_json=?1 WHERE id='attempt'",
            params![policy.to_string()],
        )?;
    } else {
        assert!(files.iter().all(|item| item["setup"].is_null()));
    }
    if main {
        assert_eq!(selected("notes")?["before"], "original notes");
    } else {
        let mut unchanged = args.clone();
        unchanged["index"] = json!(0);
        assert_eq!(send(unchanged), StatusCode::CONFLICT);
    }
    if main || single {
        // The previous result removed a file which the current result restores.
        // That path is absent from the original diff.
        let previous = uuid::Uuid::new_v4().to_string();
        fs::remove_file(repo.join("a1"))?;
        fs::write(&answer, "edit\n")?;
        let directory = snapshots.join(&previous);
        let (mut saved, _) = capture(&source, &repo, &directory)?;
        if let Some(original) = &baseline {
            saved.baseline_snapshot_id = Some(before.clone());
            saved.task_changed_paths = task_changed_paths(original, &saved)?;
        }
        let digest = write_manifest(&saved, &directory)?;
        {
            let db = app.store.lock()?;
            if single {
                db.execute(
                    "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                     VALUES('prior','task','prior','awaiting_human',?1,1,'reworked','2025-01-01','2025-01-01')",
                    [&source.head],
                )?;
                db.execute("INSERT INTO workspaces SELECT 'prior','prior',repository_identity,path,base_revision,
                    worktree_head,policy_json,'released',created_at,updated_at FROM workspaces WHERE id='attempt'", [])?;
            }
            db.execute("UPDATE attempts SET status='reworked',candidate_hash=?1,base_revision=?2,accepted_snapshot_id=?3
                        WHERE id='prior'", params![digest,source.head,main.then_some(&previous)])?;
            db.execute(
                "UPDATE attempts SET parent_attempt_id='prior' WHERE id='attempt'",
                [],
            )?;
        }
        save(
            &previous,
            if main { "accepted" } else { "candidate" },
            "prior",
            &saved,
            &digest,
        )?;
        {
            let db = app.store.lock()?;
            db.execute("INSERT INTO rework_intents(id,operation_id,parent_attempt_id,new_attempt_id,snapshot_id,
                        feedback,carry_plan_approval,scope_hash,configuration_hash,state,created_at,updated_at)
                        VALUES('intent','op','prior','attempt',?1,'change it',0,'scope','config','completed','now','now')",
                       [&previous])?;
            if single {
                db.execute_batch("INSERT INTO workflow_run_bindings(attempt_id,family,definition_state,evaluator_revision,
                    selection_hash,scope_hash,created_at) VALUES('prior','single_agent','unavailable',1,'selection','scope','then');
                    INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at)
                    SELECT 'first','prior_op',session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,'then'
                    FROM role_results WHERE id='report';")?;
                db.execute("UPDATE workflow_run_bindings SET parent_attempt_id='prior',source_snapshot_id=?1
                            WHERE attempt_id='attempt'", [&previous])?;
                db.execute("INSERT INTO workflow_result_bindings(id,attempt_id,role_result_id,role_generation_id,session_id,transcript_epoch,
                        snapshot_id,candidate_hash,criteria_hash,evidence_hash,profile_binding_hash,selected_check_revision,state,created_at,updated_at)
                        SELECT 'first_result','prior','first',role_generation_id,session_id,transcript_epoch,?1,?2,
                        'criteria','evidence','profile',0,'changes_requested','then','then' FROM workflow_result_bindings WHERE id='result'",
                        params![previous,digest])?;
            }
        }
        assert!(
            get(args.clone())?["review_snapshot_id"].is_null(),
            "Lineage alone is insufficient"
        );
        if main {
            app.store.lock()?.execute("INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                VALUES('review','op','human','rework.lineage.created','attempt','attempt','{}','then')", [])?;
        } else {
            app.store.lock()?.execute("INSERT INTO workflow_result_acceptances(id,result_binding_id,operation_id,request_hash,decision,
                expected_task_version,candidate_hash,definition_hash,profile_binding_hash,criteria_hash,check_receipts_json,feedback,child_attempt_id,created_at)
                VALUES('review','first_result','op','request','changes_requested',1,?1,'definition','profile','criteria','[]','change it','attempt','then')",
                [&digest])?;
        }
        assert_eq!(get(args.clone())?["review_snapshot_id"], previous);
        let delta = |request: Value| {
            read(
                &app.store,
                &app.paths.artifacts,
                serde_json::from_value(request)?,
                View::SinceReview(previous.clone()),
            )
        };
        let listing = delta(args.clone())?;
        assert_eq!(listing["files"].as_array().unwrap().len(), 2);
        assert_eq!(listing["files"][0]["path"], "a1");
        assert_eq!(listing["files"][0]["status"], "added");
        assert_eq!(listing["baseline"], previous);
        let mut preview = args.clone();
        preview["index"] = json!(1);
        assert_eq!(
            delta(preview.clone())?["content"],
            json!({"kind":"text","before":"edit\n","after":"done\n"})
        );
        preview["review_snapshot_id"] = json!(previous);
        assert_eq!(send(preview.clone()), StatusCode::OK);
        app.store
            .lock()?
            .execute("UPDATE snapshots SET complete=0 WHERE id=?1", [&previous])?;
        assert_eq!(send(preview), StatusCode::CONFLICT);
        assert_eq!(get(args.clone())?, list);
    }
    fs::write(destination.join("docs/answer"), "fake\n")?;
    assert!(selected("docs/answer").is_err());
    fs::rename(destination.join("docs"), destination.join("old"))?;
    fs::write(destination.join("old/answer"), "done\n")?;
    symlink("old", destination.join("docs"))?;
    assert!(selected("docs/answer").is_err());
    assert_eq!(patch(args.clone()), StatusCode::CONFLICT);
    if main {
        app.store
            .lock()?
            .execute("UPDATE snapshots SET complete=0 WHERE kind='baseline'", [])?;
    } else if isolated_trip {
        app.store
            .lock()?
            .execute("UPDATE snapshots SET complete=0 WHERE kind='candidate'", [])?;
    } else {
        app.store
            .lock()?
            .execute("UPDATE workflow_result_bindings SET state='superseded'", [])?;
    }
    assert_eq!(send(args), StatusCode::CONFLICT);
    drop(app);
    fs::remove_dir_all(root)?;
    Ok(())
}

fn verify_accepted_files(
    store: &Store,
    artifacts: &Path,
    mut request: Value,
    candidate: &SnapshotManifest,
) -> Result<()> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let mut index = 0;
    let mut parts = 0;
    while index < candidate.entries.len() {
        request["index"] = json!(index);
        let page = read(
            store,
            artifacts,
            serde_json::from_value(request.clone())?,
            View::AcceptedFiles,
        )?;
        assert!(serde_json::to_vec(&page)?.len() < 15 * 1024 * 1024);
        assert_eq!(page["index"], index);
        assert_eq!(page["entry_count"], candidate.entries.len());
        assert_eq!(page["total_bytes"], candidate.total_bytes);
        assert_eq!(page["baseline"], candidate.original_base);
        let entries = page["entries"].as_array().context("Missing files")?;
        assert!(!entries.is_empty());
        for value in entries {
            let entry = &candidate.entries[index];
            assert_eq!(
                serde_json::from_value::<SnapshotEntry>(value.clone())?,
                *entry
            );
            if entry.kind == "file" {
                let bytes = STANDARD.decode(value["data"].as_str().context("Missing file")?)?;
                assert_eq!(bytes.len() as u64, entry.bytes);
                assert_eq!(Some(hex::encode(Sha256::digest(&bytes))), entry.hash);
            } else {
                assert!(value.get("data").is_none());
            }
            index += 1;
        }
        parts += 1;
    }
    assert!(parts > 1);
    request["index"] = json!(index);
    assert!(read(
        store,
        artifacts,
        serde_json::from_value(request)?,
        View::AcceptedFiles
    )
    .is_err());
    Ok(())
}

fn verify_roundtrip(
    root: &Path,
    candidate: &SnapshotManifest,
    exported: &Value,
    count: usize,
) -> Result<()> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let base = candidate.original_base.as_str();
    let mut batches = 0;
    let mut batched = patch::Patch::default();
    isolated_changes(candidate, None, 256, |changes| {
        batches += 1;
        for change in changes {
            batched.push(
                change,
                &root.join("artifacts"),
                exported["snapshot_id"].as_str().context("Snapshot")?,
            )?;
        }
        Ok(())
    })?;
    assert!(batches > 1);
    let mut result = json!({});
    batched.finish(&mut result);
    assert_eq!(result["patch_base64"], exported["patch_base64"]);
    assert_eq!(exported["kind"], "patch");
    assert_eq!(exported["file_count"], count);
    assert_eq!(exported["baseline"], base);
    let bytes = STANDARD.decode(exported["patch_base64"].as_str().context("Missing patch")?)?;
    assert_eq!(exported["sha256"], hex::encode(Sha256::digest(&bytes)));
    let text = std::str::from_utf8(&bytes)?;
    assert!(!text.contains("unrelated line") && !text.contains("unchanged"));
    let copy = root.join("clean");
    git(
        &root.join("repo"),
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            copy.to_str().context("Test path")?,
            base,
        ],
    );
    fs::write(root.join("result.patch"), bytes)?;
    git(&copy, &["apply", "--check", "../result.patch"]);
    git(&copy, &["apply", "../result.patch"]);
    assert_eq!(
        fs::read_to_string(copy.join("docs/answer"))?,
        "unrelated line\n1\n2\n3\ndone\r\n5\n6\n7\n8"
    );
    assert_eq!(fs::read_to_string(copy.join("new \"file\""))?, "一\r\ntwo");
    assert_eq!(fs::read(copy.join("empty addition"))?, b"");
    for absent in ["removed", "empty removal"] {
        assert!(!copy.join(absent).try_exists()?);
    }
    git(&copy, &["add", "-A"]);
    git(&copy, &["commit", "-qm", "Apply the accepted patch"]);
    let integrated = workspace::inspect(&copy)?;
    let changes = crate::snapshot::verify_integration(&integrated, candidate, &integrated.head)?;
    assert_eq!(changes.len(), count);
    Ok(())
}

#[test]
fn preview_limits_include_the_lf_and_match_the_native_viewer() {
    let kind = |before| {
        Content::Text {
            before,
            after: String::new(),
        }
        .preview_kind()
    };
    assert_eq!(kind("\n".repeat(20_000)), "text");
    assert_eq!(kind("\n".repeat(20_001)), "line_limit");
    assert_eq!(kind("a".repeat(16_384)), "text");
    assert_eq!(kind("a".repeat(16_384) + "\n"), "line_limit");
}

#[test]
fn patch_is_all_or_nothing_for_unsafe_paths_modes_and_aggregate_size() -> Result<()> {
    let removal = |path, mode, size| {
        Change::new(
            0,
            path,
            Before::Git {
                mode,
                size,
                bytes: vec![b'x'; size as usize],
            },
            None,
            false,
        )
    };
    let blocked = |files: &[Change<'_>]| -> Result<Value> {
        let mut result = json!({});
        let mut patch = patch::Patch::default();
        for change in files {
            patch.push(change, Path::new("unused"), "unused")?;
        }
        patch.finish(&mut result);
        assert_eq!(result["kind"], "blocked");
        assert!(result.get("patch_base64").is_none());
        Ok(result)
    };
    assert_eq!(blocked(&[])?["reason"], "no_changes");
    let invalid = blocked(&[
        removal("../escape", 0o100644, 0),
        removal("nested/.Git/config", 0o100644, 0),
        removal("name\n+++ b/other", 0o100644, 0),
        removal("executable", 0o100755, 0),
    ])?;
    for i in 0..3 {
        assert_eq!(invalid["files"][i]["reason"], "unsafe_path");
    }
    assert_eq!(invalid["files"][3]["reason"], "permissions");
    let names = (0..16).map(|i| format!("large-{i}")).collect::<Vec<_>>();
    let huge = names
        .iter()
        .map(|name| removal(name, 0o100644, TEXT_LIMIT))
        .collect::<Vec<_>>();
    assert_eq!(blocked(&huge)?["reason"], "too_large");
    Ok(())
}

fn lesson_deadline() -> Instant {
    Instant::now() + std::time::Duration::from_secs(10)
}

fn verify_native_delivery(
    store: &Store,
    root: &Path,
    candidate: &SnapshotManifest,
    mut target: Value,
    lesson: &LessonTarget,
) -> Result<()> {
    let repo = root.join("repo");
    let artifacts = root.join("artifacts");
    target["index"] = Value::Null;
    let preview = || {
        delivery::preview(
            store,
            &artifacts,
            serde_json::from_value(target.clone()).unwrap(),
        )
    };
    let run = |command: &Value| {
        delivery::execute(store, &artifacts, serde_json::from_value(command.clone())?)
    };
    let command = |view: &Value| {
        json!({"kind":"checkout_delivery","action":view["action"],"target":target,
         "operation_id":uuid::Uuid::new_v4().to_string(),"preview":view["preview"]})
    };
    assert_eq!(preview()["state"], "blocked");
    let checkout = root.join("delivery");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            checkout.to_str().unwrap(),
            &candidate.original_base,
        ],
    );
    let checkout = checkout.canonicalize()?;
    store.lock()?.execute(
        "UPDATE projects SET repository_path=?1",
        [checkout.to_str()],
    )?;
    assert_eq!(preview()["state"], "blocked", "Live roles prevent delivery");
    store.lock()?.execute_batch(
        "UPDATE sessions SET status='exited',exit_json='{\"process_group_quiescent\":true}';
        UPDATE role_generations SET status='exited';",
    )?;
    let view = preview();
    assert_eq!(view["state"], "ready", "{view}");
    let apply = command(&view);
    let delivery = || lesson_delivery(&*store.lock()?, lesson);
    let proof =
        prepare_lesson_file(store, lesson, lesson_deadline())?.context("Missing accepted file")?;
    let checkout_id = lesson_root_id(&checkout, lesson_deadline())?;
    let matches = || {
        lesson_file_matches(
            &checkout,
            &lesson.source.path,
            &proof,
            lesson_deadline(),
            checkout_id,
        )
    };
    assert_eq!(delivery()?, None);
    assert!(!matches()?);
    let answer = checkout.join("docs/answer");
    let old = fs::read(&answer)?;
    fs::write(&answer, b"user edit")?;
    assert!(run(&apply).is_err());
    assert_eq!(fs::read(&answer)?, b"user edit");
    fs::write(&answer, &old)?;
    let other = checkout.join("empty addition");
    symlink(&answer, &other)?;
    assert_eq!(preview()["state"], "blocked");
    fs::remove_file(&other)?;
    let lock = fs::File::open(artifacts.join("delivery.lock"))?;
    fs2::FileExt::try_lock_exclusive(&lock)?;
    assert!(run(&apply)
        .unwrap_err()
        .to_string()
        .contains("Another delivery is still running"));
    fs2::FileExt::unlock(&lock)?;
    let receipt = run(&apply)?;
    assert_eq!(receipt["result"]["state"], "applied", "{receipt}");
    let applied_id = Some(Some(apply["operation_id"].as_str().unwrap().to_owned()));
    assert_eq!(delivery()?, applied_id);
    assert!(matches()?);
    fs::hard_link(&answer, checkout.join("alias"))?;
    assert!(!matches()?);
    fs::remove_file(checkout.join("alias"))?;
    assert_eq!(run(&apply)?, receipt, "Lost receipt replay");
    assert_eq!(
        fs::read_to_string(&answer)?,
        "unrelated line\n1\n2\n3\ndone\r\n5\n6\n7\n8"
    );
    assert_eq!(
        fs::read_to_string(checkout.join("new \"file\""))?,
        "一\r\ntwo"
    );
    assert!(!checkout.join("removed").try_exists()?);
    let applied = fs::read(&answer)?;
    // verify_roundtrip committed the accepted patch in a separate fixture worktree.
    let integrated = git(&root.join("clean"), &["rev-parse", "HEAD"]);
    for (name, revision, bytes, expected_match) in [
        ("lesson-old", &candidate.original_base, &old, false),
        ("lesson-updated", &integrated, &applied, true),
    ] {
        let fresh = root.join(name);
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                fresh.to_str().context("Test worktree path")?,
                revision,
            ],
        );
        let path = &lesson.source.path;
        assert_eq!(fs::read(fresh.join(path))?, bytes.as_slice());
        let root_id = lesson_root_id(&fresh, lesson_deadline())?;
        let matches_root = |id| lesson_file_matches(&fresh, path, &proof, lesson_deadline(), id);
        assert_eq!(
            matches_root(root_id)?,
            expected_match,
            "Lesson file at {name}"
        );
        if expected_match {
            let alias = root.join("redirected");
            symlink(root, &alias)?;
            assert!(lesson_root_id(&alias.join(name), lesson_deadline()).is_err());
            fs::remove_file(alias)?;

            // Preserve even the leaf inode while replacing the workspace.
            let saved = root.join("saved-worktree");
            fs::rename(&fresh, &saved)?;
            fs::create_dir(&fresh)?;
            fs::rename(saved.join("docs"), fresh.join("docs"))?;
            assert!(!matches_root(root_id)?);
            assert!(matches_root(lesson_root_id(&fresh, lesson_deadline())?)?);
            fs::rename(fresh.join("docs"), saved.join("docs"))?;
            fs::remove_dir(&fresh)?;
            fs::rename(saved, fresh)?;
        }
    }
    let mut interrupted = receipt["result"].clone();
    interrupted["state"] = "interrupted".into();
    store.lock()?.execute(
        "UPDATE operation_receipts SET operation_kind='taskdeck_delivery_pending',result_json=?1
         WHERE operation_id=?2 AND operation_kind='taskdeck_delivery'",
        params![interrupted.to_string(), apply["operation_id"].as_str()],
    )?;
    assert_eq!(delivery()?, None);
    assert!(store.lock()?.execute(
        "INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
          VALUES('racing','task','attempt',?1,'reserved','now','now')",
          [&candidate.repository_identity]).unwrap_err().to_string().contains("finish applying"));
    for sql in [
        "UPDATE tasks SET archived_at='now' WHERE id='task'",
        "UPDATE projects SET repository_path='elsewhere'",
    ] {
        assert!(store
            .lock()?
            .execute(sql, [])
            .unwrap_err()
            .to_string()
            .contains("finish applying"));
    }
    // Move one addition back into staging to model an interruption. A
    // conflict on a later file must be found before republishing this one.
    let vault = artifacts.join(format!(
        "delivery-{}",
        apply["operation_id"].as_str().unwrap()
    ));
    let mut additions = view["files"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .filter(|(_, file)| file["status"] == "added")
        .map(|(index, file)| (index, checkout.join(file["path"].as_str().unwrap())));
    let (index, first) = additions.next().unwrap();
    let (_, later) = additions.next().unwrap();
    let later_bytes = fs::read(&later)?;
    fs::rename(&first, vault.join(format!("new-{index}")))?;
    fs::write(&later, b"conflicting edit")?;
    assert_eq!(preview()["state"], "blocked");
    assert_eq!(run(&apply)?["result"]["state"], "interrupted");
    assert!(!first.try_exists()?);
    assert_eq!(fs::read(&later)?, b"conflicting edit");
    fs::write(&later, later_bytes)?;
    assert_eq!(preview()["state"], "interrupted");
    assert_eq!(
        run(&apply)?,
        receipt,
        "Reconcile a partial publication before the final receipt"
    );
    assert_eq!(delivery()?, applied_id);
    let undo = command(&preview());
    git(
        &checkout,
        &["checkout", "-q", "-b", "same-commit-new-branch"],
    );
    assert_eq!(preview()["state"], "blocked");
    assert!(run(&undo).is_err());
    git(&checkout, &["checkout", "-q", "--detach"]);
    fs::write(&answer, b"later user edit")?;
    assert!(run(&undo).is_err());
    assert_eq!(fs::read(&answer)?, b"later user edit");
    fs::write(&answer, applied)?;
    let undone = run(&undo)?;
    assert_eq!(undone["result"]["state"], "undone");
    assert_eq!(run(&apply)?, receipt);
    assert_eq!(delivery()?, None, "Replay must not supersede Undo");
    assert!(!matches()?);
    assert_eq!(fs::read(&answer)?, old);
    assert_eq!(fs::read(checkout.join("removed"))?, b"gone");
    assert!(!other.try_exists()?);
    assert_eq!(preview()["state"], "ready");

    // A conflicting edit following interruption must never be rewritten, even
    // if the user chooses to release the reservation instead of resuming it.
    let mut stopped = undone["result"].clone();
    stopped["state"] = "interrupted".into();
    store.lock()?.execute(
        "UPDATE operation_receipts SET operation_kind='taskdeck_delivery_pending',result_json=?1
         WHERE operation_id=?2 AND operation_kind='taskdeck_delivery'",
        params![stopped.to_string(), undo["operation_id"].as_str()],
    )?;
    fs::write(&answer, b"keep this edit")?;
    let pending = preview();
    assert_eq!(pending["state"], "blocked");
    assert_eq!(pending["pending"]["operation_id"], undo["operation_id"]);
    assert_eq!(pending["pending"]["preview"], undo["preview"]);
    assert_eq!(run(&undo)?["result"]["state"], "interrupted");
    let mut release = command(&pending["pending"]);
    release["action"] = "keep".into();
    let released = run(&release)?;
    assert_eq!(released["result"]["state"], "kept");
    assert_eq!(delivery()?, None);
    assert_eq!(run(&release)?, released);
    assert_eq!(run(&undo)?["result"]["state"], "kept");
    assert!(preview()["pending"].is_null());
    assert_eq!(fs::read(&answer)?, b"keep this edit");
    store
        .lock()?
        .execute("UPDATE projects SET repository_path=?1", [repo.to_str()])?;
    Ok(())
}
