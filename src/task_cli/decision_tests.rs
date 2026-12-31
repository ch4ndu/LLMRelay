use super::tests::{activate_lesson_project, context_frame, lesson_fixture, lesson_receiver};
use super::*;
use crate::domain::RoleKind;

pub(super) async fn section_page(
    app: &Application,
    context: &ExecutionContext,
    mut index: serde_json::Value,
    section: &str,
) -> Result<RoleOperation> {
    loop {
        if let Some(cursor) = index["entries"]
            .as_array()
            .context("context index")?
            .iter()
            .find(|entry| entry["name"] == section)
            .and_then(|entry| entry["first"].as_str())
        {
            return Ok(RoleOperation::ContextPage {
                cursor: cursor.into(),
            });
        }
        let cursor = index["next"].as_str().context("section cursor")?.to_owned();
        let nonce = uuid::Uuid::new_v4().to_string();
        let next = dispatch_context(
            app,
            context.clone(),
            RoleOperation::ContextPage { cursor },
            &nonce,
        )
        .await?;
        index = deliver_context(app, &nonce, next).await?.result;
    }
}

async fn deliver_context(
    app: &Application,
    nonce: &str,
    dispatch: DispatchResult,
) -> Result<RoleResponse> {
    context_frame(
        app,
        nonce,
        dispatch.result,
        dispatch.attribution.context("context attribution")?,
    )
    .await
}

#[test]
fn local_lesson_omission_requires_two_unmarked_copies() {
    let changes = [
        ((7, 3), CommitChange::Unchanged),
        ((7, 4), CommitChange::Peer),
        ((8, 3), CommitChange::Local),
        ((8, 4), CommitChange::LocalAndPeer),
    ];
    let inputs = [
        DecisionInput::Unknown,
        DecisionInput::Unmarked,
        DecisionInput::Excluded,
        DecisionInput::Marked,
    ];
    let copies: Vec<_> = inputs
        .into_iter()
        .flat_map(|input| {
            std::iter::once((input, None))
                .chain(inputs.into_iter().map(move |frame| (input, Some(frame))))
        })
        .collect();
    let mut agreed = Vec::new();
    for &delivery in &copies {
        for &lesson in &copies {
            let input = agreed_copies(delivery, lesson);
            if input != DecisionInput::Unknown {
                agreed.push((delivery, lesson, input));
            }
        }
    }
    let supported = [
        (DecisionInput::Unmarked, None),
        (DecisionInput::Excluded, Some(DecisionInput::Excluded)),
        (DecisionInput::Marked, Some(DecisionInput::Marked)),
    ];
    assert_eq!(agreed, supported.map(|copy| (copy, copy, copy.0)));

    let mut omitted = Vec::new();
    for (after, change) in changes {
        assert_eq!(CommitChange::between((7, 3), after), change);
        for direct in [true, false] {
            for input in inputs {
                if omits_lesson_after_local_write(direct, input, change) {
                    omitted.push((direct, input, change));
                }
            }
        }
    }
    assert_eq!(
        omitted,
        [CommitChange::Local, CommitChange::LocalAndPeer].map(|change| (
            true,
            DecisionInput::Unmarked,
            change
        ))
    );
}

#[test]
fn decision_input_is_unmarked_only_after_a_supported_read() -> Result<()> {
    let (root, app, context, _) = lesson_receiver("ready", RoleKind::Explorer)?;
    activate_lesson_project(&app)?;
    let input = |context: &ExecutionContext| -> Result<DecisionInput> {
        Ok(crate::knowledge::delivery::prepare_input(&app.store, context)?.0)
    };
    let select = |value: Option<&str>| -> Result<()> {
        app.store.lock()?.execute(
            "UPDATE tasks SET knowledge_selection_json=?1 WHERE id='t'",
            [value],
        )?;
        Ok(())
    };
    assert_eq!(input(&context)?, DecisionInput::Unmarked);

    let mut unsupported = context.clone();
    let ExecutionContext::Trip(actor) = &mut unsupported else {
        bail!("expected TRIP fixture")
    };
    actor.role = RoleKind::FinalReviewer;
    assert_eq!(input(&unsupported)?, DecisionInput::Unknown);

    select(Some("{}"))?;
    assert_eq!(input(&context)?, DecisionInput::Unknown);
    select(Some(r#"{"request":{"selection":[{"decision":"v1"}]}}"#))?;
    assert!(input(&context).is_err());
    select(None)?;

    crate::knowledge::freeze_decision_fixture(&app.store)?;
    assert_eq!(input(&context)?, DecisionInput::Marked);
    let base = app.context_base(&unsupported, &RoleOperation::Context, None)?;
    assert!(base["task"].get("knowledge").is_none());
    assert!(base.get("project_ledger").is_none());
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn decision_missing_flush_cannot_be_confirmed_by_another_read() -> Result<()> {
    let (root, app, context, _) = lesson_receiver("ready", RoleKind::Explorer)?;
    activate_lesson_project(&app)?;
    let (_, manifest) = crate::knowledge::freeze_decision_fixture(&app.store)?;
    let first = dispatch_context(&app, context.clone(), RoleOperation::Context, "lost").await?;
    assert!(first.result["lessons"].is_array());
    std::fs::remove_file(root.join("server.rs"))?;
    let (server, client) = UnixStream::pair()?;
    drop(client);
    let (_, mut writer) = server.into_split();
    let response = RoleResponse {
        ok: true,
        result: first.result,
        error: None,
    };
    assert!(send_response(
        &app,
        &mut writer,
        "lost",
        false,
        response,
        first.attribution
    )
    .await
    .is_err());
    let evidence = || {
        app.store
            .knowledge_decision_receipts("p", "t", "a", &manifest.id, None, 32)
    };
    let unknown = evidence()?;
    assert_eq!(unknown["items"][0]["delivery"], "unknown");
    let retry = dispatch_context(&app, context.clone(), RoleOperation::Context, "retry").await?;
    let delivered = deliver_context(&app, "retry", retry).await?;
    assert!(delivered.ok && delivered.result.get("lessons").is_none());
    assert_eq!(
        delivered.result["task"]["knowledge"],
        manifest.preview.block
    );
    assert_eq!(evidence()?, unknown);
    let peer = app.store.admission_connection()?;
    for (nonce, sql) in [
        ("changed", "UPDATE tasks SET version=version+1 WHERE id='t'"),
        (
            "revoked",
            "UPDATE role_credentials SET revoked_at='now' WHERE id='c'",
        ),
    ] {
        let dispatch =
            dispatch_context(&app, context.clone(), RoleOperation::Context, nonce).await?;
        assert_eq!(peer.execute(sql, [])?, 1);
        let refused = deliver_context(&app, nonce, dispatch).await?;
        assert!(!refused.ok && refused.result.is_null());
        assert_eq!(evidence()?, unknown);
    }
    drop(peer);
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn decision_role_history_filters_omissions_and_rechecks_archives() -> Result<()> {
    let (root, app, context, _) = lesson_receiver("ready", RoleKind::Explorer)?;
    activate_lesson_project(&app)?;
    let (_, manifest) = crate::knowledge::freeze_decision_fixture(&app.store)?;
    let ordinary = crate::knowledge::approved_fixture_note(&app.store, "ordinary", "OpenPolicy")?;
    let ledger_id = |entry: &str| -> Result<String> {
        Ok(app.store.lock()?.query_row(
            "SELECT l.id FROM project_ledger l JOIN knowledge_events e ON e.id=l.source_id
             WHERE l.kind='knowledge' AND e.entry_id=?1 AND e.kind='approved'",
            [entry],
            |row| row.get(0),
        )?)
    };
    let cite = |id: &str| -> Result<()> {
        app.store.lock()?.execute(
            "UPDATE tasks SET description=?1 WHERE id='t'",
            [format!("[Project ledger {id}]")],
        )?;
        Ok(())
    };
    let chosen = ledger_id(&manifest.request.selection[0].entry_id)?;
    let omitted = ledger_id(&manifest.request.selection[1].entry_id)?;
    cite(&chosen)?;
    let direct =
        dispatch_context(&app, context.clone(), RoleOperation::Context, "citation").await?;
    assert_eq!(direct.result["project_ledger"]["cited"]["withheld"], true);
    let open = ledger_id(&ordinary.id)?;
    cite(&open)?;
    let index =
        dispatch_context(&app, context.clone(), RoleOperation::ContextIndex, "index").await?;
    let revision = &index.result["revision"].as_str().unwrap()[..32];
    let scope = index.result["scope"].as_str().unwrap();
    let lookup = |term: &str| RoleOperation::ContextPage {
        cursor: format!("v1:ledger:0:{revision}:{scope}:{term}"),
    };
    for term in [
        chosen.as_str(),
        omitted.as_str(),
        "ChosenPolicy",
        "OmittedPolicy",
    ] {
        let read = dispatch_context(&app, context.clone(), lookup(term), "hidden").await?;
        let reply = deliver_context(&app, "hidden", read).await?;
        assert!(reply.ok && reply.result["entry"].is_null() && reply.result["next"].is_null());
    }
    let direct =
        dispatch_context(&app, context.clone(), RoleOperation::Context, "ordinary").await?;
    let search = dispatch_context(&app, context, lookup("OpenPolicy"), "search").await?;
    assert_eq!(search.result["entry"]["id"], open);
    assert_eq!(direct.result["project_ledger"]["cited"]["id"], open);
    app.store.knowledge_mutate(
        &crate::domain::KnowledgeUserActor {
            user_id: "user".into(),
        },
        &crate::domain::KnowledgeMutationRequest {
            operation_id: "archive".into(),
            project_id: "p".into(),
            mutation: crate::domain::KnowledgeMutation::Archive {
                entry_id: ordinary.id,
                expected_version: ordinary.version,
            },
        },
    )?;
    for (nonce, dispatch) in [("ordinary", direct), ("search", search)] {
        let reply = deliver_context(&app, nonce, dispatch).await?;
        assert!(!reply.ok && reply.result.is_null());
    }
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn lesson_direct_rebuilds_across_peer_commits_without_decision_writes() -> Result<()> {
    const UNRELATED: &str = "UPDATE projects SET updated_at=updated_at||' later' WHERE id='p'";
    const VERSION: &str = "UPDATE tasks SET version=version+1 WHERE id='t'";
    const ATTENTION: &str = "UPDATE tasks SET attention='paused' WHERE id='t'";
    const MEMORY_OFF: &str = "INSERT INTO project_memory(project_id,enabled,revision,generation)
         VALUES('p',0,1,1) ON CONFLICT(project_id) DO UPDATE
         SET enabled=0,revision=revision+1,generation=generation+1";
    let (root, app, context, _) = lesson_fixture()?;
    activate_lesson_project(&app)?;
    let peer = app.store.admission_connection()?;
    // Turning memory off leaves every later reply without hints.
    let cases: [(&str, Option<&str>, bool, &[&str]); 7] = [
        ("unrelated", None, true, &[UNRELATED]),
        ("changed", None, true, &[VERSION]),
        ("changed-memory", None, true, &[VERSION, MEMORY_OFF]),
        ("plain-unrelated", None, false, &[UNRELATED]),
        ("page-unrelated", Some("task"), false, &[UNRELATED]),
        ("page-changed", Some("task"), false, &[VERSION]),
        ("plain-attention", None, false, &[ATTENTION]),
    ];
    for (nonce, section, hinted, writes) in cases {
        let operation = match section {
            Some(section) => {
                let index =
                    dispatch_context(&app, context.clone(), RoleOperation::ContextIndex, "index")
                        .await?;
                section_page(&app, &context, index.result, section).await?
            }
            None => RoleOperation::Context,
        };
        let dispatch = dispatch_context(&app, context.clone(), operation, nonce).await?;
        let original = dispatch.result.clone();
        assert_eq!(original["lessons"].is_array(), hinted, "{nonce}");
        let before = dispatch.attribution.as_ref().unwrap().projection_changes;
        for sql in writes {
            assert_eq!(peer.execute(sql, [])?, 1);
        }
        let after = crate::ledger::read_version(&*app.store.lock()?)?;
        assert_eq!(before.0, after.0);
        assert_ne!(before.1, after.1);
        let reply = deliver_context(&app, nonce, dispatch).await?;
        let served: i64 = peer.query_row(
            "SELECT count(*) FROM lesson_receipts WHERE request_id=?1",
            [nonce],
            |row| row.get(0),
        )?;
        if writes == [UNRELATED] {
            assert!(reply.ok, "{nonce}");
            assert_eq!(reply.result, original);
            assert_eq!(served, i64::from(hinted));
        } else {
            assert!(!reply.ok && reply.result.is_null(), "{nonce}");
            assert!(reply.result.get("lessons").is_none());
            assert_eq!(served, 0);
        }
    }
    let count: i64 = peer.query_row(
        "SELECT count(*) FROM knowledge_operation_receipts",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(count, 0);
    drop(peer);
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn decision_socket_reserves_exact_mixed_frame_and_requires_all_task_pages() -> Result<()> {
    use sha2::{Digest, Sha256};
    let (root, app, context, _) = lesson_receiver("ready", RoleKind::Explorer)?;
    activate_lesson_project(&app)?;
    let (entry, manifest) = crate::knowledge::freeze_decision_fixture(&app.store)?;
    let peer = app.store.admission_connection()?;
    let evidence = || {
        app.store
            .knowledge_decision_receipts("p", "t", "a", &manifest.id, None, 32)
    };
    let expired =
        dispatch_context(&app, context.clone(), RoleOperation::Context, "expired").await?;
    let attribution = expired.attribution.context("mixed attribution")?;
    let lesson = attribution.lesson.context("mixed lesson")?;
    let mut bytes = serde_json::to_vec(&RoleResponse {
        ok: true,
        result: expired.result,
        error: None,
    })?;
    bytes.push(b'\n');
    assert!(crate::ledger::reserve_lesson_response(
        &app.store,
        &context,
        &lesson,
        &bytes,
        std::time::Instant::now(),
        attribution.stamp,
        |_| panic!("expired reservation rebuilt context")
    )?
    .is_none());
    assert_eq!(evidence()?["delivery"], "unverified");
    for nonce in ["original", "duplicate"] {
        let dispatch =
            dispatch_context(&app, context.clone(), RoleOperation::Context, nonce).await?;
        assert_eq!(dispatch.result["task"]["knowledge"], manifest.preview.block);
        assert!(dispatch.result["lessons"].is_array());
        peer.execute("UPDATE projects SET updated_at=?1 WHERE id='p'", [nonce])?;
        let delivered = deliver_context(&app, nonce, dispatch).await?;
        assert!(delivered.ok && delivered.result["lessons"].is_array());
        let mut bytes = serde_json::to_vec(&delivered)?;
        bytes.push(b'\n');
        let digest = hex::encode(Sha256::digest(bytes));
        let (frame, first, lesson): (String,String,String) = peer.query_row(
            "SELECT json_extract(result_json,'$.frame'),json_extract(result_json,'$.nonce'),
                (SELECT response_digest FROM lesson_receipts WHERE request_id=?1 AND served_at IS NOT NULL)
             FROM knowledge_operation_receipts WHERE json_extract(result_json,'$.kind')='reserved'",
            [nonce], |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
        assert_eq!(frame, digest);
        assert_eq!(lesson, digest);
        assert_eq!(first, hex::encode(Sha256::digest(b"original")));
        assert_eq!(evidence()?["delivery"], "locally_flushed");
        assert_eq!(evidence()?["items"].as_array().unwrap().len(), 1);
        let status = app
            .store
            .knowledge_decision_status("p", "t", "a", &manifest.id)?;
        assert_eq!(status["items"][0]["delivery"], "locally_flushed");
        assert_eq!(status["items"][1]["delivery"], "unverified");
    }
    let key: String = peer.query_row(
        "SELECT operation_id FROM knowledge_operation_receipts WHERE length(operation_id)>128 LIMIT 1",
        [], |row|row.get(0))?;
    let actor = crate::domain::KnowledgeUserActor {
        user_id: "user".into(),
    };
    let archive = crate::domain::KnowledgeMutation::Archive {
        entry_id: entry.id.clone(),
        expected_version: entry.version,
    };
    let mutation = crate::domain::KnowledgeMutationRequest {
        operation_id: key.clone(),
        project_id: "p".into(),
        mutation: archive,
    };
    assert!(app
        .store
        .knowledge_mutate(&actor, &mutation)
        .unwrap_err()
        .to_string()
        .contains("128"));
    let selected = &manifest.request.selection[0];
    assert!(app
        .store
        .knowledge_revalidate(
            &actor,
            "p",
            &key,
            &entry.id,
            &selected.revision_id,
            entry.version,
            &selected.observation_fingerprint
        )
        .unwrap_err()
        .to_string()
        .contains("128"));
    let index =
        dispatch_context(&app, context.clone(), RoleOperation::ContextIndex, "index").await?;
    let index = deliver_context(&app, "index", index).await?;
    assert!(index.ok);
    assert_eq!(evidence()?["items"].as_array().unwrap().len(), 1);
    let mut operation = section_page(&app, &context, index.result, "task").await?;
    let mut task = String::new();
    loop {
        let nonce = uuid::Uuid::new_v4().to_string();
        let page = dispatch_context(&app, context.clone(), operation, &nonce).await?;
        let result = deliver_context(&app, &nonce, page).await?.result;
        task.push_str(result["chunk"].as_str().context("task chunk")?);
        if result["page"] == 0 {
            assert!(result["next"].is_string());
            assert_eq!(evidence()?["delivery"], "partial");
        }
        let Some(next) = result["next"].as_str() else {
            break;
        };
        operation = RoleOperation::ContextPage {
            cursor: next.into(),
        };
    }
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&task)?["knowledge"],
        manifest.preview.block
    );
    let full = evidence()?;
    assert_eq!(full["items"].as_array().unwrap().len(), 2);
    assert_eq!(full["delivery"], "locally_flushed");
    let first = app
        .store
        .knowledge_decision_receipts("p", "t", "a", &manifest.id, None, 1)?;
    let next = first["next"].as_str().context("group cursor")?;
    let second =
        app.store
            .knowledge_decision_receipts("p", "t", "a", &manifest.id, Some(next), 1)?;
    assert!(first["partial"] == true && second["partial"] == true);
    assert_ne!(first["items"][0]["group"], second["items"][0]["group"]);
    let sensitive: i64 = peer.query_row(
        "SELECT count(*) FROM knowledge_operation_receipts WHERE length(operation_id)>128
          AND (instr(result_json,'ChosenPolicy') OR instr(result_json,'OmittedPolicy') OR instr(result_json,'original'))",
        [], |row|row.get(0))?;
    assert_eq!(sensitive, 0);
    drop(peer);
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn decision_archive_blocks_built_direct_page_and_old_cursor() -> Result<()> {
    let (root, app, context, _) = lesson_receiver("ready", RoleKind::Explorer)?;
    activate_lesson_project(&app)?;
    let (entry, manifest) = crate::knowledge::freeze_decision_fixture(&app.store)?;
    let index =
        dispatch_context(&app, context.clone(), RoleOperation::ContextIndex, "index").await?;
    let start = section_page(&app, &context, index.result, "task").await?;
    let first = dispatch_context(&app, context.clone(), start, "one").await?;
    let first = deliver_context(&app, "one", first).await?;
    let operation = RoleOperation::ContextPage {
        cursor: first.result["next"].as_str().context("page two")?.into(),
    };
    let page = dispatch_context(&app, context.clone(), operation.clone(), "two").await?;
    let mixed = dispatch_context(&app, context.clone(), RoleOperation::Context, "mixed").await?;
    assert!(mixed.result["lessons"].is_array());
    let stamp = mixed.attribution.as_ref().unwrap().stamp;
    app.store.knowledge_mutate(
        &crate::domain::KnowledgeUserActor {
            user_id: "user".into(),
        },
        &crate::domain::KnowledgeMutationRequest {
            operation_id: "archive".into(),
            project_id: "p".into(),
            mutation: crate::domain::KnowledgeMutation::Archive {
                entry_id: entry.id,
                expected_version: entry.version,
            },
        },
    )?;
    assert_eq!(
        crate::ledger::memory_stamp(&*app.store.lock()?, "p")?,
        stamp
    );
    for (nonce, dispatch) in [("mixed", mixed), ("two", page)] {
        let refused = deliver_context(&app, nonce, dispatch).await?;
        assert!(!refused.ok && refused.result.is_null());
    }
    assert!(dispatch_context(&app, context.clone(), operation, "stale")
        .await
        .is_err());
    let fresh = dispatch_context(&app, context, RoleOperation::Context, "fresh").await?;
    let safe = deliver_context(&app, "fresh", fresh).await?;
    assert!(safe.ok && safe.result["task"].get("knowledge").is_none());
    let page = app
        .store
        .knowledge_decision_receipts("p", "t", "a", &manifest.id, None, 32)?;
    assert_eq!(page["delivery"], "partial");
    assert_eq!(page["items"][0]["confirmed"], 1);
    let status = app
        .store
        .knowledge_decision_status("p", "t", "a", &manifest.id)?;
    assert_eq!(status["items"][0]["current"], false);
    assert_eq!(status["items"][0]["delivery"], "unknown");
    let count: i64 = app.store.lock()?.query_row(
        "SELECT count(*) FROM lesson_receipts WHERE request_id='mixed'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(count, 0);
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn decision_reaches_each_eligible_role_with_its_own_receipt() -> Result<()> {
    for role in [
        RoleKind::Manager,
        RoleKind::Explorer,
        RoleKind::PlanReviewer,
        RoleKind::Implementer,
    ] {
        let (root, app, context, _) = lesson_receiver("ready", role)?;
        activate_lesson_project(&app)?;
        let (_, manifest) = crate::knowledge::freeze_decision_fixture(&app.store)?;
        let read = dispatch_context(&app, context, RoleOperation::Context, "read").await?;
        let reply = deliver_context(&app, "read", read).await?;
        assert!(reply.ok, "{role}");
        assert_eq!(reply.result["task"]["knowledge"], manifest.preview.block);
        let page = app
            .store
            .knowledge_decision_receipts("p", "t", "a", &manifest.id, None, 32)?;
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        assert_eq!(page["items"][0]["role"], role.to_string());
        assert_eq!(page["items"][0]["positions"], serde_json::json!([0]));
        assert_eq!(page["items"][0]["delivery"], "locally_flushed");
        drop(app);
        std::fs::remove_dir_all(root)?;
    }
    Ok(())
}

#[tokio::test]
async fn code_reviewer_reads_only_ordinary_entries_from_a_mixed_manifest() -> Result<()> {
    let (root, app, context, _) = lesson_receiver("ready", RoleKind::CodeReviewer)?;
    activate_lesson_project(&app)?;
    let (chosen, ordinary, manifest) = crate::knowledge::freeze_mixed_decision_fixture(&app.store)?;
    let input = crate::knowledge::delivery::prepare_input(&app.store, &context)?.0;
    assert_eq!(input, DecisionInput::Excluded);
    let mut hidden = vec!["ChosenPolicy".to_owned(), "OmittedPolicy".to_owned()];
    for item in &manifest.preview.items[..2] {
        hidden.push(item.selection.entry_id.clone());
        hidden.push(item.selection.revision_id.clone());
    }
    let conceals = |value: &serde_json::Value| {
        let text = value.to_string();
        hidden.iter().all(|term| !text.contains(term.as_str()))
    };

    let direct = dispatch_context(&app, context.clone(), RoleOperation::Context, "direct").await?;
    let direct = deliver_context(&app, "direct", direct).await?;
    assert!(direct.ok && conceals(&direct.result));
    let block: serde_json::Value =
        serde_json::from_str(direct.result["task"]["knowledge"].as_str().unwrap())?;
    assert_eq!(block["entries"].as_array().unwrap().len(), 1);
    assert_eq!(block["entries"][0]["entry_id"], ordinary.id);

    let index =
        dispatch_context(&app, context.clone(), RoleOperation::ContextIndex, "index").await?;
    let index = deliver_context(&app, "index", index).await?.result;
    let revision = index["revision"].as_str().unwrap()[..32].to_owned();
    let scope = index["scope"].as_str().unwrap().to_owned();
    let lookup = |term: &str| RoleOperation::ContextPage {
        cursor: format!("v1:ledger:0:{revision}:{scope}:{term}"),
    };
    for term in ["ChosenPolicy", "OmittedPolicy"] {
        let read = dispatch_context(&app, context.clone(), lookup(term), "hidden").await?;
        let reply = deliver_context(&app, "hidden", read).await?;
        assert!(reply.ok && reply.result["entry"].is_null() && reply.result["next"].is_null());
    }
    let found = dispatch_context(&app, context.clone(), lookup("OrdinaryNote"), "found").await?;
    assert!(found.result["entry"].is_object());

    let start = section_page(&app, &context, index, "task").await?;
    let mut operation = start.clone();
    let mut task = String::new();
    loop {
        let nonce = uuid::Uuid::new_v4().to_string();
        let page = dispatch_context(&app, context.clone(), operation, &nonce).await?;
        let result = deliver_context(&app, &nonce, page).await?.result;
        task.push_str(result["chunk"].as_str().context("task chunk")?);
        let Some(next) = result["next"].as_str() else {
            break;
        };
        operation = RoleOperation::ContextPage {
            cursor: next.into(),
        };
    }
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&task)?["knowledge"],
        direct.result["task"]["knowledge"]
    );

    app.store.knowledge_mutate(
        &crate::domain::KnowledgeUserActor {
            user_id: "user".into(),
        },
        &crate::domain::KnowledgeMutationRequest {
            operation_id: "archive".into(),
            project_id: "p".into(),
            mutation: crate::domain::KnowledgeMutation::Archive {
                entry_id: chosen.id,
                expected_version: chosen.version,
            },
        },
    )?;
    let after = dispatch_context(&app, context.clone(), RoleOperation::Context, "after").await?;
    let after = deliver_context(&app, "after", after).await?;
    assert_eq!(
        after.result["task"]["knowledge"],
        direct.result["task"]["knowledge"]
    );
    app.store
        .lock()?
        .execute("UPDATE tasks SET version=version+1 WHERE id='t'", [])?;
    assert!(dispatch_context(&app, context, start, "stale")
        .await
        .is_err());
    let page = app
        .store
        .knowledge_decision_receipts("p", "t", "a", &manifest.id, None, 32)?;
    assert_eq!(page["items"], serde_json::json!([]));
    assert_eq!(page["delivery"], "unverified");
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn code_reviewer_hint_survives_peer_commits_but_not_changed_authority() -> Result<()> {
    const UNRELATED: &str = "UPDATE projects SET updated_at=updated_at||' later' WHERE id='p'";
    let (root, app, context, _) = lesson_receiver("ready", RoleKind::CodeReviewer)?;
    activate_lesson_project(&app)?;
    let (_, _, manifest) = crate::knowledge::freeze_mixed_decision_fixture(&app.store)?;
    let peer = app.store.admission_connection()?;
    let recorded_and_served = |nonce: &str| -> Result<(i64, i64)> {
        Ok(peer.query_row(
            "SELECT count(*),count(served_at) FROM lesson_receipts WHERE request_id=?1",
            [nonce],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    };
    for nonce in ["peer", "own", "mixed"] {
        let dispatch =
            dispatch_context(&app, context.clone(), RoleOperation::Context, nonce).await?;
        assert!(dispatch.result["lessons"].is_array());
        let original = serde_json::to_vec(&dispatch.result)?;
        if nonce != "own" {
            assert_eq!(peer.execute(UNRELATED, [])?, 1);
        }
        if nonce != "peer" {
            assert_eq!(app.store.lock()?.execute(UNRELATED, [])?, 1);
        }
        let reply = deliver_context(&app, nonce, dispatch).await?;
        assert!(reply.ok, "{nonce}");
        assert_eq!(serde_json::to_vec(&reply.result)?, original, "{nonce}");
        assert_eq!(recorded_and_served(nonce)?, (1, 1), "{nonce}");
    }
    for (nonce, sql) in [
        ("changed", "UPDATE tasks SET version=version+1 WHERE id='t'"),
        (
            "revoked",
            "UPDATE role_credentials SET revoked_at='now' WHERE id='c'",
        ),
    ] {
        let dispatch =
            dispatch_context(&app, context.clone(), RoleOperation::Context, nonce).await?;
        assert_eq!(peer.execute(sql, [])?, 1);
        let refused = deliver_context(&app, nonce, dispatch).await?;
        assert!(!refused.ok && refused.result.is_null());
        assert_eq!(recorded_and_served(nonce)?, (0, 0), "{nonce}");
    }
    let page = app
        .store
        .knowledge_decision_receipts("p", "t", "a", &manifest.id, None, 32)?;
    assert_eq!(page["items"], serde_json::json!([]));
    drop(peer);
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn decision_use_requires_the_exact_recipient_list() -> Result<()> {
    for role in [RoleKind::Explorer, RoleKind::CodeReviewer] {
        let (root, app, context, _) = lesson_receiver("ready", role)?;
        activate_lesson_project(&app)?;
        let (_, _, manifest) = crate::knowledge::freeze_mixed_decision_fixture(&app.store)?;
        let supported = ["manager", "explorer", "plan_reviewer", "implementer"];
        let prepare = || crate::knowledge::delivery::prepare_input(&app.store, &context);
        let status = || {
            app.store
                .knowledge_decision_status("p", "t", "a", &manifest.id)
        };
        for recipients in [
            &[
                "manager",
                "explorer",
                "plan_reviewer",
                "implementer",
                "code_reviewer",
            ][..],
            &["explorer", "manager", "plan_reviewer", "implementer"],
            &["manager", "explorer", "plan_reviewer"],
            &["single_agent"],
            &[],
        ] {
            crate::knowledge::replace_decision_recipients(&app.store, &manifest, recipients)?;
            assert!(prepare().is_err(), "{role} {recipients:?}");
            assert_eq!(status()?["items"][0]["current"], false);
            assert!(app.store.knowledge_manifest("p", &manifest.id).is_ok());
        }
        crate::knowledge::replace_decision_recipients(&app.store, &manifest, &supported)?;
        assert_ne!(prepare()?.0, DecisionInput::Unknown);
        assert_eq!(status()?["items"][0]["current"], true);
        drop(app);
        std::fs::remove_dir_all(root)?;
    }
    Ok(())
}
