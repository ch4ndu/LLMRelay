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

enum Fixture {
    Main,
    SingleAgent,
    IsolatedTrip,
}

fn snapshot_diff(fixture: Fixture) -> Result<()> {
    let main = matches!(fixture, Fixture::Main);
    let isolated_trip = matches!(fixture, Fixture::IsolatedTrip);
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
    fs::write(&answer, "base\n")?;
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
    fs::write(&answer, "done\n")?;
    symlink("docs/answer", repo.join("link"))?;
    fs::write(repo.join("empty"), "")?;
    fs::write(repo.join("binary"), b"bad\0data")?;
    fs::File::create(repo.join("large"))?.set_len(TEXT_LIMIT + 1)?;
    if isolated_trip {
        use std::os::unix::fs::PermissionsExt;
        fs::write(repo.join("executable"), b"")?;
        fs::set_permissions(repo.join("executable"), fs::Permissions::from_mode(0o755))?;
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
    if let Some(original) = baseline {
        candidate.baseline_snapshot_id = Some(before.clone());
        candidate.task_changed_paths = task_changed_paths(&original, &candidate)?;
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
        if main { "accepted" } else { "candidate" },
        "attempt",
        &candidate,
        &hash,
    )?;
    if matches!(fixture, Fixture::SingleAgent) {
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
    fs::write(&answer, "later edit\n")?;
    git(&repo, &["commit", "-qam", "Change checkout after freeze"]);
    let args =
        json!({"task_id":"task","attempt_id":"attempt","snapshot_id":id,"candidate_hash":hash});
    let send = |body: Value| {
        crate::server::desktop::dispatch(
            &app,
            &[],
            crate::control::DesktopRequest {
                incarnation: app.service_boot_id().into(),
                method: "POST".into(),
                path: "/api/snapshot-diff".into(),
                body,
            },
        )
        .status()
    };
    assert_eq!(send(args.clone()), StatusCode::OK);
    let mut invalid = args.clone();
    invalid["path"] = json!("../private");
    assert_eq!(send(invalid), StatusCode::UNPROCESSABLE_ENTITY);
    let get = |args: Value| {
        read(
            &app.store,
            &app.paths.artifacts,
            serde_json::from_value(args)?,
        )
    };
    let list = get(args.clone())?;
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
    fs::write(destination.join("docs/answer"), "fake\n")?;
    assert!(selected("docs/answer").is_err());
    fs::rename(destination.join("docs"), destination.join("old"))?;
    fs::write(destination.join("old/answer"), "done\n")?;
    symlink("old", destination.join("docs"))?;
    assert!(selected("docs/answer").is_err());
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
