use super::{
    bounded, bounded_json, current_observation_in, decision, delivery, entry_in, has_decisions,
    hash_text, knowledge_revision_in, project_scope_in, require_decision_admission,
    require_version, NextRunAuthorization, NextRunKnowledge, TaskKnowledgeConfirmation,
    KNOWLEDGE_BLOCK_BYTES, MANIFEST_BYTES, MAX_SELECTION, MAX_SOURCES, PREVIEW_REQUEST_BYTES,
    PREVIEW_RESPONSE_BYTES, REFERENCE_WARNING,
};
use crate::domain::{
    DecisionUse, KnowledgeConsumer, KnowledgeDecisionSource, KnowledgeDisposition,
    KnowledgeFreshness, KnowledgeManifest, KnowledgeManifestBinding, KnowledgePreview,
    KnowledgePreviewItem, KnowledgePreviewRequest, KnowledgeSelection, KnowledgeSourceSelector,
};
use crate::store::{json_hash, Store};
use anyhow::{bail, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::collections::BTreeSet;

pub(crate) fn validate_preview_request(request: &KnowledgePreviewRequest) -> Result<()> {
    bounded_json(request, PREVIEW_REQUEST_BYTES)?;
    bounded(&request.project_id, 128, "Project ID")?;
    if request.selection.len() > MAX_SELECTION {
        bail!("Select at most 16 knowledge entries")
    }
    match &request.consumer {
        KnowledgeConsumer::Schedule { schedule_id } => {
            if has_decisions(&request.selection) {
                bail!("Decisions require an explicit task selection")
            }
            bounded(schedule_id, 128, "Schedule ID")?;
        }
        KnowledgeConsumer::Task {
            task_id,
            parent_attempt_id,
            continuation,
            parent_binding_id,
        } => {
            bounded(task_id, 128, "Task ID")?;
            for value in [parent_attempt_id, continuation, parent_binding_id]
                .into_iter()
                .flatten()
            {
                bounded(value, 128, "Task continuation identity")?;
            }
        }
    }
    let mut entries = BTreeSet::new();
    for selection in &request.selection {
        bounded(&selection.entry_id, 128, "Entry ID")?;
        bounded(&selection.revision_id, 128, "Revision ID")?;
        bounded(
            &selection.observation_fingerprint,
            128,
            "Observation fingerprint",
        )?;
        if !entries.insert(&selection.entry_id) {
            bail!("Select each knowledge entry only once")
        }
    }
    Ok(())
}

pub(super) fn wrapped_block(entries: &[serde_json::Value]) -> Result<String> {
    if entries.is_empty() {
        return Ok(String::new());
    }
    Ok(serde_json::to_string(
        &serde_json::json!({"warning":REFERENCE_WARNING,"entries":entries}),
    )?)
}

pub fn effective_knowledge_digest(items: &[KnowledgePreviewItem]) -> Result<String> {
    if items
        .iter()
        .any(|item| item.selection.decision == DecisionUse::V1)
    {
        return json_hash(&(2, "effective_knowledge", items));
    }
    let identities: Vec<_> = items
        .iter()
        .map(|item| {
            (
                &item.selection.entry_id,
                &item.selection.revision_id,
                &item.content_hash,
                &item.source_identity_hash,
                item.disposition,
            )
        })
        .collect();
    json_hash(&(1, "effective_knowledge", identities))
}

pub(crate) fn knowledge_preview_in(
    connection: &Connection,
    request: &KnowledgePreviewRequest,
) -> Result<KnowledgePreview> {
    preview_for_binding_in(connection, request, None)
}

fn preview_for_binding_in(
    connection: &Connection,
    request: &KnowledgePreviewRequest,
    freezing: Option<&str>,
) -> Result<KnowledgePreview> {
    validate_preview_request(request)?;
    project_scope_in(connection, &request.project_id)?;
    let consumer = has_decisions(&request.selection)
        .then(|| decision::consumer_in(connection, request, freezing))
        .transpose()?;
    let mut source_count = 0;
    if let KnowledgeConsumer::Schedule { schedule_id } = &request.consumer {
        let current: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM recipe_schedules WHERE id=?1 AND project_id=?2
             AND version=?3 AND archived_at IS NULL)",
            params![
                schedule_id,
                request.project_id,
                request.expected_consumer_version
            ],
            |row| row.get(0),
        )?;
        if !current {
            bail!("Schedule changed; refresh and preview its authorization again")
        }
    }
    let mut included = Vec::new();
    let mut items = Vec::new();
    for selection in &request.selection {
        let entry = entry_in(connection, &request.project_id, &selection.entry_id)?;
        require_version(&entry, selection.expected_entry_version)?;
        if entry.approved_revision_id.as_ref() != Some(&selection.revision_id) {
            bail!("Select the exact current approved revision; this revision is a draft or was superseded")
        }
        let revision = knowledge_revision_in(
            connection,
            &request.project_id,
            &selection.entry_id,
            &selection.revision_id,
        )?;
        source_count += revision.sources.len();
        if consumer.is_some() && source_count > MAX_SOURCES {
            bail!("Select at most 16 total sources when including decisions.")
        }
        if revision.id != selection.revision_id && selection.decision == DecisionUse::V1 {
            bail!("The selected decision revision is unavailable.")
        }
        let observation = current_observation_in(connection, &request.project_id, &revision)?;
        if observation.restore_operation_id.is_some() {
            bail!("Revalidate this revision's sources after database restore before previewing a new attachment")
        }
        if observation.fingerprint != selection.observation_fingerprint {
            bail!("Source observation changed; refresh and preview again")
        }
        let decision = match selection.decision {
            DecisionUse::Ordinary => None,
            DecisionUse::V1 => Some(decision::evidence_in(
                connection,
                &entry,
                &revision,
                &observation,
                consumer.as_ref().context("Missing task selection")?,
            )?),
        };
        let warning = match observation.state {
            KnowledgeFreshness::Verified if decision.is_some() && revision.sources.iter().any(|source|
                matches!(source.selector, KnowledgeSourceSelector::UserAssertion)
            ) => Some("Includes an unverified direct user assertion".to_owned()),
            KnowledgeFreshness::Verified => None,
            KnowledgeFreshness::UserAssertion => Some("Direct user assertion; no external verification".to_owned()),
            KnowledgeFreshness::NeedsRevalidation => Some("Source bytes or checked scope changed; review and acknowledge this observation".to_owned()),
            KnowledgeFreshness::SourceUnavailable => Some("Exact source unavailable; original approved statement and source identity retained".to_owned()),
        };
        if matches!(
            observation.state,
            KnowledgeFreshness::NeedsRevalidation | KnowledgeFreshness::SourceUnavailable
        ) && !selection.acknowledged_warning
        {
            bail!(
                "Review and acknowledge this exact source warning before previewing the attachment"
            )
        }
        let provenance: Vec<_> = revision
            .sources
            .iter()
            .map(KnowledgeDecisionSource::from)
            .collect();
        let mut text = serde_json::json!({"entry_id":entry.id,"revision_id":revision.id,"title":revision.title,
            "statement":revision.statement,"sources":provenance,"freshness":observation.state,"warning":warning});
        if let Some(evidence) = &decision {
            text["decision"] = serde_json::json!({
                "version":1, "use":"advisory", "project_id":entry.project_id,
                "approved_at":evidence.approved_at, "expires_at":evidence.expires_at,
                "checked_at":observation.checked_at,
            });
        }
        let text_hash = json_hash(&text)?;
        included.push(text);
        let candidate = wrapped_block(&included)?;
        let disposition = if serde_json::to_vec(&candidate)?.len() > KNOWLEDGE_BLOCK_BYTES {
            included.pop();
            KnowledgeDisposition::OmittedByteLimit
        } else {
            KnowledgeDisposition::Included
        };
        items.push(KnowledgePreviewItem {
            selection: selection.clone(),
            decision,
            content_hash: revision.content_hash,
            source_identity_hash: json_hash(&revision.sources)?,
            freshness: observation.state,
            checked_at: observation.checked_at,
            warning,
            disposition,
            text_hash,
        });
    }
    if !request.selection.is_empty() && included.is_empty() {
        bail!(
            "No selected entry fits the knowledge byte limit. Select a smaller approved statement."
        )
    }
    let block = wrapped_block(&included)?;
    let block_hash = hash_text(&block);
    let effective_digest = preview_digest(&items, &block_hash)?;
    let mut preview = KnowledgePreview {
        block_serialized_bytes: serde_json::to_vec(&block)?.len(),
        block,
        block_hash,
        block_limit: KNOWLEDGE_BLOCK_BYTES,
        selected_count: items.len(),
        included_count: included.len(),
        omitted_count: items.len() - included.len(),
        items,
        effective_digest,
        fingerprint: String::new(),
        requires_consumer_validation: true,
    };
    if consumer.is_some() {
        decision::check_preview_in(connection, request, &preview)?;
    }
    preview.fingerprint = if let KnowledgeConsumer::Schedule { schedule_id } = &request.consumer {
        // Routine cadence bookkeeping changes the optimistic version, not the pinned selection.
        json_hash(&(
            1,
            &request.project_id,
            schedule_id,
            &request.selection,
            &preview,
        ))?
    } else {
        json_hash(&(1, request, &preview))?
    };
    bounded_json(&preview, PREVIEW_RESPONSE_BYTES)?;
    Ok(preview)
}

pub(super) fn preview_digest(items: &[KnowledgePreviewItem], block_hash: &str) -> Result<String> {
    let digest = effective_knowledge_digest(items)?;
    if items.iter().any(|item| item.decision.is_some()) {
        json_hash(&(2, digest, block_hash))
    } else {
        Ok(digest)
    }
}

pub(crate) fn task_preview_fingerprint(
    request: &KnowledgePreviewRequest,
    mut preview: KnowledgePreview,
) -> Result<String> {
    preview.fingerprint.clear();
    json_hash(&(1, request, preview))
}

pub(crate) fn schedule_knowledge_preview_in(
    connection: &Connection,
    project: &str,
    schedule: &str,
    version: i64,
    selection: Vec<KnowledgeSelection>,
) -> Result<KnowledgePreview> {
    knowledge_preview_in(
        connection,
        &KnowledgePreviewRequest {
            project_id: project.into(),
            consumer: KnowledgeConsumer::Schedule {
                schedule_id: schedule.into(),
            },
            expected_consumer_version: version,
            user_text: String::new(),
            selection,
        },
    )
}

// Derives task input only; the caller still validates the stored execution grant before admission.
pub(crate) fn schedule_task_knowledge_confirmation_in(
    connection: &Connection,
    project: &str,
    schedule: &str,
    task: &str,
    pinned: &KnowledgePreview,
) -> Result<TaskKnowledgeConfirmation> {
    let (schedule_version, task_version): (i64, i64) = connection.query_row(
        "SELECT s.version,t.version FROM recipe_schedules s JOIN task_recipe_bindings b
         ON b.schedule_id=s.id AND b.recipe_revision_id=s.recipe_revision_id
         JOIN tasks t ON t.id=b.task_id AND t.project_id=s.project_id
         WHERE s.id=?1 AND s.project_id=?2 AND t.id=?3 AND t.lifecycle='backlog' AND t.archived_at IS NULL",
        params![schedule,project,task], |row| Ok((row.get(0)?,row.get(1)?)),
    )?;
    let selection = pinned
        .items
        .iter()
        .map(|item| item.selection.clone())
        .collect::<Vec<_>>();
    let current = schedule_knowledge_preview_in(
        connection,
        project,
        schedule,
        schedule_version,
        selection.clone(),
    )?;
    if serde_json::to_value(&current.items)? != serde_json::to_value(&pinned.items)?
        || current.block_hash != pinned.block_hash
    {
        bail!("Scheduled knowledge changed; hold this occurrence and authorize future runs again")
    }
    let request = KnowledgePreviewRequest {
        project_id: project.into(),
        consumer: KnowledgeConsumer::Task {
            task_id: task.into(),
            parent_attempt_id: None,
            continuation: None,
            parent_binding_id: None,
        },
        expected_consumer_version: task_version,
        user_text: task_knowledge_input_in(connection, task)?,
        selection,
    };
    validate_task_knowledge_consumer_in(connection, &request)?;
    let preview_fingerprint = knowledge_preview_in(connection, &request)?.fingerprint;
    Ok(TaskKnowledgeConfirmation {
        request,
        preview_fingerprint,
    })
}

pub fn prepare_knowledge_manifest_in(
    transaction: &Transaction<'_>,
    request: &KnowledgePreviewRequest,
    expected_preview: &str,
    binding: KnowledgeManifestBinding,
) -> Result<KnowledgeManifest> {
    bounded(expected_preview, 128, "Preview fingerprint")?;
    let KnowledgeManifestBinding::TaskAttempt { attempt_id } = &binding;
    let preview = preview_for_binding_in(transaction, request, Some(attempt_id))?;
    if preview.fingerprint != expected_preview {
        bail!("Knowledge preview changed; preview and confirm again")
    }
    match (&request.consumer, &binding) {
        (
            KnowledgeConsumer::Task {
                task_id,
                parent_attempt_id,
                ..
            },
            KnowledgeManifestBinding::TaskAttempt { attempt_id },
        ) => {
            bounded(attempt_id, 128, "Attempt ID")?;
            let owned: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id WHERE a.id=?1 AND t.id=?2 AND t.project_id=?3)",
                params![attempt_id, task_id, request.project_id], |row| row.get(0))?;
            if !owned {
                bail!("The manifest attempt belongs to another task or project")
            }
            if has_decisions(&request.selection) {
                let base: String = transaction.query_row(
                    "SELECT base_revision FROM attempts WHERE id=?1 AND parent_attempt_id IS ?2
                     AND setup_operation_id IS NULL AND status!='capability_validation'",
                    params![attempt_id, parent_attempt_id],
                    |row| row.get(0),
                )?;
                decision::check_base(&preview, &base)?;
            }
        }
        _ => bail!("Knowledge manifest consumer and binding do not match"),
    }
    let mut sources = Vec::new();
    for selection in &request.selection {
        sources.push(
            knowledge_revision_in(
                transaction,
                &request.project_id,
                &selection.entry_id,
                &selection.revision_id,
            )?
            .sources,
        );
    }
    Ok(KnowledgeManifest {
        id: uuid::Uuid::new_v4().to_string(),
        project_id: request.project_id.clone(),
        binding,
        request: request.clone(),
        preview,
        sources,
        created_at: Utc::now().to_rfc3339(),
    })
}

pub fn insert_knowledge_manifest_in(
    transaction: &Transaction<'_>,
    manifest: &KnowledgeManifest,
) -> Result<()> {
    bounded(&manifest.id, 128, "Manifest ID")?;
    let KnowledgeManifestBinding::TaskAttempt { attempt_id } = &manifest.binding;
    let prepared = prepare_knowledge_manifest_in(
        transaction,
        &manifest.request,
        &manifest.preview.fingerprint,
        manifest.binding.clone(),
    )?;
    if prepared.sources.len() != manifest.sources.len()
        || json_hash(&prepared.sources)? != json_hash(&manifest.sources)?
        || json_hash(&prepared.preview)? != json_hash(&manifest.preview)?
        || manifest.project_id != prepared.project_id
    {
        bail!("Knowledge manifest facts do not match the confirmed preview")
    }
    bounded_json(manifest, MANIFEST_BYTES)?;
    transaction.execute(
        "INSERT INTO knowledge_manifests(id,project_id,attempt_id,manifest_json,manifest_hash,created_at) VALUES(?1,?2,?3,?4,?5,?6)",
        params![manifest.id, manifest.project_id, attempt_id, serde_json::to_string(manifest)?, json_hash(manifest)?, manifest.created_at],
    )?;
    for (position, item) in manifest.preview.items.iter().enumerate() {
        transaction.execute("INSERT INTO knowledge_manifest_items(manifest_id,position,entry_id,revision_id) VALUES(?1,?2,?3,?4)",
            params![manifest.id, position as i64, item.selection.entry_id, item.selection.revision_id])?;
    }
    Ok(())
}

impl Store {
    pub fn knowledge_manifest(&self, project: &str, id: &str) -> Result<KnowledgeManifest> {
        bounded(id, 128, "Manifest ID")?;
        let connection = self.lock()?;
        project_scope_in(&connection, project)?;
        let body: String = connection.query_row(
            "SELECT manifest_json FROM knowledge_manifests WHERE project_id=?1 AND id=?2",
            params![project, id],
            |row| row.get(0),
        )?;
        if body.len() > MANIFEST_BYTES {
            bail!("The stored knowledge manifest exceeds its size limit")
        }
        let manifest: KnowledgeManifest = serde_json::from_str(&body)?;
        if decision::marked(&manifest) {
            let KnowledgeManifestBinding::TaskAttempt { attempt_id } = &manifest.binding;
            decision::validate_manifest_in(&connection, attempt_id, &manifest)?;
        }
        Ok(manifest)
    }
}

pub(crate) fn record_knowledge_hold_in(
    transaction: &Transaction<'_>,
    task: &str,
    parent: &str,
    continuation: &str,
    result_binding: &str,
    review_binding: Option<&str>,
    reason: &str,
    authorization: NextRunAuthorization,
) -> Result<()> {
    let version: i64 =
        transaction.query_row("SELECT version FROM tasks WHERE id=?1", [task], |row| {
            row.get(0)
        })?;
    let previous = next_run_knowledge_in(transaction, task)?;
    if let Some(existing) = &previous {
        if existing.parent_attempt_id == parent
            && existing.continuation_kind == continuation
            && existing.parent_result_binding_id == result_binding
            && existing.parent_review_binding_id.as_deref() == review_binding
            && existing.expected_task_version == version
            && existing.hold_reason.is_some()
        {
            return Ok(());
        }
    }
    let preparation = NextRunKnowledge {
        version: previous.map_or(1, |previous| previous.version + 1),
        parent_attempt_id: parent.into(),
        continuation_kind: continuation.into(),
        parent_result_binding_id: result_binding.into(),
        parent_review_binding_id: review_binding.map(str::to_owned),
        expected_task_version: version,
        confirmation: None,
        hold_reason: Some(format!("Prepare next-run knowledge: {reason}")),
        authorization: Some(authorization),
    };
    transaction.execute(
        "UPDATE tasks SET knowledge_preparation_json=?1,attention='needs_input' WHERE id=?2",
        params![serde_json::to_string(&preparation)?, task],
    )?;
    Ok(())
}

pub(crate) fn task_knowledge_input_in(connection: &Connection, task: &str) -> Result<String> {
    let (title, description, criteria): (String, String, String) = connection.query_row(
        "SELECT title,description,acceptance_criteria_json FROM tasks WHERE id=?1",
        [task],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    json_hash(&serde_json::json!({"title":title,"description":description,
        "acceptance_criteria":serde_json::from_str::<serde_json::Value>(&criteria)?}))
}

pub(crate) fn validate_task_knowledge_consumer_in(
    connection: &Connection,
    request: &KnowledgePreviewRequest,
) -> Result<()> {
    let KnowledgeConsumer::Task {
        task_id,
        parent_attempt_id,
        ..
    } = &request.consumer
    else {
        bail!("Select a task knowledge consumer")
    };
    let current: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND project_id=?2 AND version=?3 AND archived_at IS NULL)",
        params![task_id, request.project_id, request.expected_consumer_version], |row| row.get(0),
    )?;
    if !current || request.user_text != task_knowledge_input_in(connection, task_id)? {
        bail!("The task changed; refresh its knowledge preview before continuing")
    }
    if let Some(parent) = parent_attempt_id {
        let current: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND task_id=?2)",
            params![parent, task_id],
            |row| row.get(0),
        )?;
        if !current {
            bail!("The parent attempt changed; refresh before preparing the next run")
        }
    }
    Ok(())
}

pub(crate) fn attempt_knowledge_manifest_in(
    connection: &Connection,
    attempt: &str,
) -> Result<Option<KnowledgeManifest>> {
    let raw: Option<String> = connection
        .query_row(
            "SELECT manifest_json FROM knowledge_manifests WHERE attempt_id=?1",
            [attempt],
            |row| row.get(0),
        )
        .optional()?;
    raw.map(|raw| {
        let manifest = serde_json::from_str(&raw)?;
        if decision::marked(&manifest) {
            decision::validate_manifest_in(connection, attempt, &manifest)?;
        }
        Ok(manifest)
    })
    .transpose()
}

pub(crate) fn next_run_knowledge_in(
    connection: &Connection,
    task: &str,
) -> Result<Option<NextRunKnowledge>> {
    let raw: Option<String> = connection.query_row(
        "SELECT knowledge_preparation_json FROM tasks WHERE id=?1",
        [task],
        |row| row.get(0),
    )?;
    raw.map(|raw| serde_json::from_str(&raw).map_err(Into::into))
        .transpose()
}

pub(crate) fn task_knowledge_confirmation_in(
    connection: &Connection,
    task: &str,
) -> Result<Option<TaskKnowledgeConfirmation>> {
    Ok(task_knowledge_for_admission_in(connection, task)?.map(|(confirmation, _)| confirmation))
}

pub(crate) fn task_knowledge_for_admission_in(
    connection: &Connection,
    task: &str,
) -> Result<Option<(TaskKnowledgeConfirmation, KnowledgePreview)>> {
    let raw: Option<String> = connection.query_row(
        "SELECT knowledge_selection_json FROM tasks WHERE id=?1",
        [task],
        |row| row.get(0),
    )?;
    let confirmation: Option<TaskKnowledgeConfirmation> =
        raw.map(|raw| serde_json::from_str(&raw)).transpose()?;
    let Some(confirmation) = confirmation else {
        return Ok(None);
    };
    validate_task_knowledge_consumer_in(connection, &confirmation.request)?;
    if has_decisions(&confirmation.request.selection)
        && !matches!(&confirmation.request.consumer, KnowledgeConsumer::Task {
            task_id, parent_attempt_id: None, continuation: None, parent_binding_id: None,
        } if task_id == task)
    {
        bail!("This decision selection does not belong to the queued task.")
    }
    let preview = knowledge_preview_in(connection, &confirmation.request)?;
    if preview.fingerprint != confirmation.preview_fingerprint {
        bail!("Knowledge changed; open the task knowledge selector, preview and confirm again")
    }
    Ok(Some((confirmation, preview)))
}

pub(crate) fn continuation_knowledge_in(
    connection: &Connection,
    task: &str,
    parent: &str,
    continuation: &str,
    result_binding: &str,
    review_binding: Option<&str>,
) -> Result<TaskKnowledgeConfirmation> {
    let current: bool = connection.query_row("SELECT ?1=(SELECT id FROM attempts WHERE task_id=?2 ORDER BY created_at DESC,rowid DESC LIMIT 1)", params![parent,task], |row|row.get(0))?;
    if !current {
        bail!("The parent attempt changed; refresh before continuing")
    }
    let (project, version): (String, i64) = connection.query_row(
        "SELECT project_id,version FROM tasks WHERE id=?1",
        [task],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if let Some(preparation) = next_run_knowledge_in(connection, task)? {
        if preparation.parent_attempt_id == parent && preparation.continuation_kind == continuation
        {
            if preparation.parent_result_binding_id != result_binding
                || preparation.parent_review_binding_id.as_deref() != review_binding
                || preparation.expected_task_version != version
            {
                bail!("The prepared continuation changed; refresh and prepare knowledge again")
            }
            if let Some(confirmation) = preparation.confirmation {
                validate_task_knowledge_consumer_in(connection, &confirmation.request)?;
                let preview = knowledge_preview_in(connection, &confirmation.request)?;
                if preview.fingerprint != confirmation.preview_fingerprint {
                    bail!("Knowledge changed; preview and prepare the next run again")
                }
                if has_decisions(&confirmation.request.selection) {
                    if !matches!(&confirmation.request.consumer, KnowledgeConsumer::Task {
                        task_id, parent_attempt_id: Some(id), continuation: Some(kind), parent_binding_id: Some(binding),
                    } if task_id == task && id == parent && kind == continuation && binding == result_binding)
                        || preview
                            .items
                            .iter()
                            .filter_map(|item| item.decision.as_ref())
                            .any(|facts| facts.review_binding_id.as_deref() != review_binding)
                    {
                        bail!("The prepared decision no longer matches this continuation.")
                    }
                    let base: String = connection.query_row(
                        "SELECT base_revision FROM attempts WHERE id=?1",
                        [parent],
                        |row| row.get(0),
                    )?;
                    require_decision_admission(&preview, &base)?;
                }
                return Ok(confirmation);
            }
            bail!(
                "{}",
                preparation
                    .hold_reason
                    .as_deref()
                    .unwrap_or("Prepare knowledge for the next run")
            )
        }
    }
    let inherited = attempt_knowledge_manifest_in(connection, parent)?;
    let selection = inherited
        .as_ref()
        .map(|manifest| manifest.request.selection.clone())
        .unwrap_or_default();
    let request = KnowledgePreviewRequest {
        project_id: project,
        consumer: KnowledgeConsumer::Task {
            task_id: task.into(),
            parent_attempt_id: Some(parent.into()),
            continuation: Some(continuation.into()),
            parent_binding_id: Some(result_binding.into()),
        },
        expected_consumer_version: version,
        user_text: task_knowledge_input_in(connection, task)?,
        selection,
    };
    validate_task_knowledge_consumer_in(connection, &request)?;
    let preview = knowledge_preview_in(connection, &request)?;
    if has_decisions(&request.selection) {
        let frozen = inherited.context("Missing frozen decisions")?;
        if frozen.preview.effective_digest != preview.effective_digest {
            bail!("The decision changed. Preview and prepare the exact next run.")
        }
        let base: String = connection.query_row(
            "SELECT base_revision FROM attempts WHERE id=?1",
            [parent],
            |row| row.get(0),
        )?;
        require_decision_admission(&preview, &base)?;
    }
    Ok(TaskKnowledgeConfirmation {
        request,
        preview_fingerprint: preview.fingerprint,
    })
}

pub(crate) fn freeze_task_knowledge_in(
    transaction: &Transaction<'_>,
    confirmation: &TaskKnowledgeConfirmation,
    attempt: &str,
) -> Result<()> {
    validate_task_knowledge_consumer_in(transaction, &confirmation.request)?;
    let KnowledgeConsumer::Task {
        task_id,
        parent_attempt_id,
        ..
    } = &confirmation.request.consumer
    else {
        bail!("Select a task knowledge consumer")
    };
    let bound: bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND task_id=?2 AND parent_attempt_id IS ?3)",
        params![attempt,task_id,parent_attempt_id], |row|row.get(0))?;
    if !bound {
        bail!("The attempt does not match this exact prepared continuation")
    }
    let manifest = prepare_knowledge_manifest_in(
        transaction,
        &confirmation.request,
        &confirmation.preview_fingerprint,
        KnowledgeManifestBinding::TaskAttempt {
            attempt_id: attempt.into(),
        },
    )?;
    insert_knowledge_manifest_in(transaction, &manifest)?;
    if let Some(parent) = parent_attempt_id {
        transaction.execute(
            "UPDATE tasks SET knowledge_preparation_json=NULL WHERE id=?1
             AND json_extract(knowledge_preparation_json,'$.parent_attempt_id')=?2",
            params![task_id, parent],
        )?;
    }
    Ok(())
}

pub(crate) fn advance_task_knowledge_version_in(
    transaction: &Transaction<'_>,
    task: &str,
    previous_version: i64,
) -> Result<()> {
    let raw: Option<String> = transaction.query_row(
        "SELECT knowledge_selection_json FROM tasks WHERE id=?1",
        [task],
        |row| row.get(0),
    )?;
    let Some(raw) = raw else { return Ok(()) };
    let mut confirmation: TaskKnowledgeConfirmation = serde_json::from_str(&raw)?;
    if confirmation.request.expected_consumer_version != previous_version
        || confirmation.request.user_text != task_knowledge_input_in(transaction, task)?
    {
        bail!("Knowledge changed; preview and confirm again before making this task Ready")
    }
    let mut advanced = confirmation.request.clone();
    advanced.expected_consumer_version = previous_version + 1;
    let preview = knowledge_preview_in(transaction, &advanced)?;
    let fingerprint = preview.fingerprint.clone();
    if task_preview_fingerprint(&confirmation.request, preview)? != confirmation.preview_fingerprint
    {
        bail!("Knowledge changed; preview and confirm again before making this task Ready")
    }
    confirmation.request = advanced;
    confirmation.preview_fingerprint = fingerprint;
    transaction.execute(
        "UPDATE tasks SET knowledge_selection_json=?1 WHERE id=?2",
        params![serde_json::to_string(&confirmation)?, task],
    )?;
    Ok(())
}

pub(crate) fn attempt_knowledge_digest_in(
    connection: &Connection,
    attempt: &str,
) -> Result<String> {
    match attempt_knowledge_manifest_in(connection, attempt)? {
        Some(manifest) => Ok(manifest.preview.effective_digest),
        None => effective_knowledge_digest(&[]),
    }
}

pub(crate) fn attach_frozen_task_knowledge_in(
    connection: &Connection,
    attempt: &str,
    context: &mut serde_json::Value,
    decision: Option<&delivery::Projection>,
) -> Result<()> {
    let block = if let Some(projection) = decision {
        projection.block_for(attempt)?
    } else if let Some(manifest) = attempt_knowledge_manifest_in(connection, attempt)? {
        if decision::marked(&manifest) {
            bail!("This role cannot read the frozen decision.")
        }
        Some(manifest.preview.block)
    } else {
        None
    };
    if let Some(block) = block {
        let reserved = serde_json::to_vec(&block)?.len();
        let current = serde_json::to_vec(context)?.len();
        if current + reserved + ",\"knowledge\":".len() > 1024 * 1024 {
            bail!("The task context has no room for its frozen knowledge block; shorten task context or guidance before retrying")
        }
        context["task"]["knowledge"] = block.into();
    }
    if serde_json::to_vec(context)?.len() > 1024 * 1024 {
        bail!("The task context exceeds 1 MiB; shorten task context or guidance before retrying")
    }
    Ok(())
}

pub(crate) fn task_knowledge_projection_in(
    connection: &Connection,
    task: &str,
) -> Result<serde_json::Value> {
    let (selection, preparation): (Option<String>, Option<String>) = connection.query_row(
        "SELECT knowledge_selection_json,knowledge_preparation_json FROM tasks WHERE id=?1",
        [task],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut statement = connection.prepare("SELECT manifest_json FROM knowledge_manifests WHERE attempt_id IN (SELECT id FROM attempts WHERE task_id=?1) ORDER BY created_at,id")?;
    let manifests = statement.query_map([task], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?.into_iter()
        .map(|raw| {
            let manifest: KnowledgeManifest = serde_json::from_str(&raw)?;
            Ok(serde_json::json!({"id":manifest.id,"binding":manifest.binding,"created_at":manifest.created_at,
                "block_hash":manifest.preview.block_hash,"effective_digest":manifest.preview.effective_digest,
                "selected_count":manifest.preview.selected_count,"included_count":manifest.preview.included_count,
                "omitted_count":manifest.preview.omitted_count,
                "availability":if decision::marked(&manifest) { "Frozen. Check decision status before use." } else { "Frozen and available in context" },
                "delivery":"unverified"}))
        }).collect::<serde_json::Result<Vec<_>>>()?;
    let draft: bool = connection.query_row(
        "SELECT lifecycle IN ('backlog','ready') FROM tasks WHERE id=?1",
        [task],
        |row| row.get(0),
    )?;
    let admission_hold = if draft {
        task_knowledge_confirmation_in(connection, task)
            .err()
            .map(|error| error.to_string())
    } else {
        None
    };
    Ok(
        serde_json::json!({"selection":selection.map(|raw|serde_json::from_str::<serde_json::Value>(&raw)).transpose()?,
        "preparation":preparation.map(|raw|serde_json::from_str::<serde_json::Value>(&raw)).transpose()?,
        "admission_hold":admission_hold,
        "manifests":manifests,
        "preview_user_text":task_knowledge_input_in(connection, task)?}),
    )
}
