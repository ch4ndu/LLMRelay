use super::*;
use chrono::{DateTime, Duration};
use std::collections::BTreeMap;

pub(crate) mod delivery;
pub(crate) mod receipts;

pub(crate) fn has_decisions(selection: &[KnowledgeSelection]) -> bool {
    selection
        .iter()
        .any(|item| item.decision == DecisionUse::V1)
}

pub(super) fn same_repository(a: &KnowledgeRepositoryScope, b: &KnowledgeRepositoryScope) -> bool {
    a.repository_identity == b.repository_identity && a.repository_path == b.repository_path
}

/// The only roles that may read a decision, in the order recorded as evidence.
pub(super) const RECIPIENTS: [&str; 4] = ["manager", "explorer", "plan_reviewer", "implementer"];

const RECHECK: &str =
    "The committed source changed or is unavailable. Recheck the decision before selecting it.";
const RUN_CHANGED: &str =
    "Source changed since this run. Recheck and select the decision for the next run.";

fn inspect(scope: &KnowledgeRepositoryScope) -> Result<crate::workspace::RepositoryInfo> {
    registered_repository(scope).map_err(|_| anyhow::anyhow!(RECHECK))
}

pub(super) fn observe_files(
    scope: &KnowledgeRepositoryScope,
    sources: &[KnowledgeSource],
    facts: &mut [Option<KnowledgeSourceObservation>],
) -> Result<()> {
    if sources.len() > MAX_SOURCES {
        bail!("Select at most 16 decision sources")
    }
    if facts.iter().all(Option::is_some) {
        return Ok(());
    }
    for source in sources {
        if matches!(source.selector, KnowledgeSourceSelector::Repository { .. }) {
            validate_selector(&source.selector)?;
            if !source
                .repository_scope
                .as_ref()
                .is_some_and(|original| same_repository(original, scope))
            {
                bail!(RECHECK)
            }
        }
    }
    let repository = inspect(scope)?;
    let mut files = BTreeMap::new();
    for (source, fact) in sources.iter().zip(facts) {
        let KnowledgeSourceSelector::Repository { commit, path } = &source.selector else {
            continue;
        };
        for revision in [commit, &repository.head] {
            files.entry((revision, path)).or_insert_with(|| {
                committed_file(&repository, revision, path)
                    .map(|(text, mode)| (hash_text(&text), mode))
                    .ok()
            });
        }
        let original = files.get(&(commit, path)).and_then(Option::as_ref);
        let current = files
            .get(&(&repository.head, path))
            .and_then(Option::as_ref);
        let mut observed = KnowledgeSourceObservation {
            committed_file_v1: None,
            lesson_available: None,
            identity_hash: source.identity_hash.clone(),
            original_content_hash: source.content_hash.clone(),
            observed_content_hash: None,
            checked_scope: Some(scope.clone()),
            state: KnowledgeFreshness::SourceUnavailable,
            reason: RECHECK.into(),
        };
        if let (Some((hash, mode)), Some((current_hash, current_mode))) = (original, current) {
            observed.observed_content_hash = Some(current_hash.clone());
            if hash == &source.content_hash && current_hash == hash && current_mode == mode {
                observed.committed_file_v1 = Some(KnowledgeFileProof {
                    commit: repository.head.clone(),
                    mode: mode.clone(),
                });
                observed.state = KnowledgeFreshness::Verified;
                observed.reason =
                    "Exact file bytes and mode matched at the observed commit.".into();
            } else {
                observed.state = KnowledgeFreshness::NeedsRevalidation;
                observed.reason = "Cited file content or mode changed. Review a new draft.".into();
            }
        }
        *fact = Some(observed);
    }
    if inspect(scope)?.head != repository.head {
        bail!(RECHECK)
    }
    Ok(())
}

pub(crate) fn check_base(preview: &KnowledgePreview, base: &str) -> Result<()> {
    for item in &preview.items {
        if let Some(commit) = item
            .decision
            .as_ref()
            .and_then(|d| d.verified_commit.as_deref())
        {
            if commit != base {
                bail!("The task base differs from the verified decision source. Review the base and select again.")
            }
        }
    }
    Ok(())
}

pub(super) fn needs_repository(preview: &KnowledgePreview) -> bool {
    preview.items.iter().any(|item| {
        item.decision
            .as_ref()
            .is_some_and(|d| d.verified_commit.is_some())
    })
}

pub(super) fn check_head(
    scope: &KnowledgeRepositoryScope,
    preview: &KnowledgePreview,
) -> Result<()> {
    let repository = inspect(scope)?;
    check_base(preview, &repository.head).map_err(|_| anyhow::anyhow!(RECHECK))
}

pub(super) fn check_preview_in(
    db: &Connection,
    request: &KnowledgePreviewRequest,
    preview: &KnowledgePreview,
) -> Result<()> {
    if let KnowledgeConsumer::Task {
        parent_attempt_id: Some(parent),
        ..
    } = &request.consumer
    {
        let base: String = db.query_row(
            "SELECT base_revision FROM attempts WHERE id=?1",
            [parent],
            |row| row.get(0),
        )?;
        check_base(preview, &base)?;
    }
    let now = Utc::now();
    for facts in preview
        .items
        .iter()
        .filter_map(|item| item.decision.as_ref())
    {
        expiry(time(&facts.approved_at)?, now)?;
    }
    Ok(())
}

fn assessment_in(db: &Connection, project: &str, attempt: &str, result: &str) -> Result<()> {
    let entry: String = db.query_row(
        "SELECT l.id FROM role_results r JOIN role_generations g ON g.id=r.role_generation_id
         JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
         JOIN project_ledger l ON l.kind='assessment' AND l.source_id=r.id
            AND l.project_id=t.project_id AND l.task_id=t.id AND l.attempt_id=a.id
         WHERE t.project_id=?1 AND t.archived_at IS NULL AND a.id=?2 AND r.id=?3
           AND NOT EXISTS(SELECT 1 FROM role_result_supersessions WHERE role_result_id=r.id)
           AND NOT EXISTS(SELECT 1 FROM project_ledger WHERE project_id=t.project_id AND supersedes=l.id)",
        params![project, attempt, result], |row| row.get(0),
    ).optional()?.context("The assessment is missing, corrected or superseded. Review the decision.")?;
    if crate::ledger::lesson_withdrawn(db, project, &entry)? {
        bail!("The supporting assessment was withdrawn. Review the decision.")
    }
    Ok(())
}

fn review_result_in(db: &Connection, attempt: &str, review: &str) -> Result<String> {
    db.query_row(
        "SELECT min(rr.id) FROM review_requests r
         JOIN role_generations g ON g.id=r.role_generation_id AND g.attempt_id=r.attempt_id
           AND g.role=CASE r.review_kind WHEN 'code' THEN 'code_reviewer'
               WHEN 'plan' THEN 'plan_reviewer' WHEN 'final' THEN 'final_verifier' END
         JOIN sessions s ON s.role_generation_id=g.id AND s.id=r.session_id
         JOIN role_results rr ON rr.session_id=s.id AND rr.role_generation_id=g.id
           AND rr.outcome=r.verdict AND rr.consumed_at IS NOT NULL
         WHERE r.id=?1 AND r.attempt_id=?2 AND r.delivery_state='finished'
           AND json_extract(rr.metadata_json,'$.review_request_id')=r.id
           AND json_extract(rr.metadata_json,'$.review_kind')=r.review_kind
           AND json_extract(rr.metadata_json,'$.candidate_hash')=r.candidate_hash
           AND NOT EXISTS(SELECT 1 FROM role_result_supersessions WHERE role_result_id=rr.id)
         HAVING count(*)=1",
        params![review, attempt],
        |row| row.get(0),
    )
    .optional()?
    .context("The exact consumed review is unavailable or ambiguous.")
}

fn explorer_in(db: &Connection, project: &str, attempt: &str, decision: &str) -> Result<()> {
    let result: String = db
        .query_row(
            "SELECT min(r.id) FROM trip_explorer_decisions d
         JOIN role_generations g ON g.id=d.role_generation_id AND g.attempt_id=d.attempt_id
         JOIN role_results r ON r.role_generation_id=g.id
         WHERE d.id=?1 AND d.attempt_id=?2 AND d.activated=1 AND g.role='explorer'
           AND json_extract(r.metadata_json,'$.explorer_decision_id')=d.id HAVING count(*)=1",
            params![decision, attempt],
            |row| row.get(0),
        )
        .optional()?
        .context("The exact Explorer result is unavailable or ambiguous.")?;
    assessment_in(db, project, attempt, &result)
}

fn validate_origin_in(
    db: &Connection,
    project: &str,
    selector: &KnowledgeSourceSelector,
) -> Result<()> {
    use HistorySourceKind as Kind;
    match selector {
        KnowledgeSourceSelector::Historical { source } => {
            let active: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND project_id=?2 AND archived_at IS NULL)",
                params![source.task_id, project], |row| row.get(0),
            )?;
            if !active {
                bail!("The source task is archived or unavailable.")
            }
            let attempt = || {
                source
                    .attempt_id
                    .as_deref()
                    .context("Missing source attempt")
            };
            match source.kind {
                Kind::Report => assessment_in(db, project, attempt()?, &source.id)?,
                Kind::Review => {
                    let result = review_result_in(db, attempt()?, &source.id)?;
                    assessment_in(db, project, attempt()?, &result)?;
                }
                Kind::ExplorerDecision => explorer_in(db, project, attempt()?, &source.id)?,
                Kind::Task | Kind::Comment | Kind::ResultAcceptance | Kind::Rework => {}
            }
        }
        KnowledgeSourceSelector::Finding { parent, .. } => match parent {
            KnowledgeFindingParent::Explorer {
                decision_id,
                attempt_id,
            } => {
                explorer_in(db, project, attempt_id, decision_id)?;
            }
            KnowledgeFindingParent::SingleAgentReview {
                delivery_id,
                role_result_id,
                attempt_id,
            } => {
                let exact: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM single_agent_review_results r
                     JOIN single_agent_review_deliveries d ON d.id=r.delivery_id
                     JOIN role_results rr ON rr.id=r.role_result_id
                       AND rr.role_generation_id=d.role_generation_id AND rr.session_id=d.session_id
                     WHERE d.id=?1 AND r.role_result_id=?2 AND d.attempt_id=?3)",
                    params![delivery_id, role_result_id, attempt_id],
                    |row| row.get(0),
                )?;
                if !exact {
                    bail!("The exact Single agent review is unavailable.")
                }
                assessment_in(db, project, attempt_id, role_result_id)?;
            }
        },
        KnowledgeSourceSelector::Lesson { entry_id, .. } => {
            if crate::ledger::lesson_withdrawn(db, project, entry_id)? {
                bail!("The supporting lesson was withdrawn.")
            }
        }
        KnowledgeSourceSelector::Repository { .. } | KnowledgeSourceSelector::UserAssertion => {}
    }
    Ok(())
}

fn expiry(approved: DateTime<Utc>, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
    let expires = approved
        .checked_add_signed(Duration::days(7))
        .context("Invalid approval time")?;
    if approved > now {
        bail!("The approval time is in the future. Review the decision.")
    }
    if now >= expires {
        bail!("Decision expired. Approve a new reviewed draft and select it again.")
    }
    Ok(expires)
}

#[test]
fn decision_lifetime_is_half_open_and_cannot_start_in_the_future() -> Result<()> {
    let approved = time("2026-12-20T12:00:00-06:00")?;
    let deadline = time("2026-12-27T18:00:00Z")?;
    assert_eq!(
        expiry(approved, deadline - Duration::milliseconds(1))?,
        deadline
    );
    assert!(expiry(approved, deadline).is_err());
    assert!(expiry(approved, approved - Duration::seconds(1)).is_err());
    assert!(time("missing").is_err());
    Ok(())
}

fn time(value: &str) -> Result<DateTime<Utc>> {
    Ok(DateTime::parse_from_rfc3339(value)
        .context("Invalid decision timestamp")?
        .with_timezone(&Utc))
}

fn verified_sources_in(
    db: &Connection,
    project: &str,
    revision: &KnowledgeRevision,
    observation: &KnowledgeObservation,
) -> Result<Option<String>> {
    let recorded = observation_in(db, &revision.id)?;
    if observation.revision_id != revision.id
        || observation.restore_operation_id.is_some()
        || recorded.fingerprint != observation_hash(&recorded)?
        || recorded.checked_at != observation.checked_at
        || revision.sources.is_empty()
        || revision.sources.len() > MAX_SOURCES
        || revision.sources.len() != observation.sources.len()
        || time(&observation.check_started_at)? > time(&observation.checked_at)?
        || time(&observation.checked_at)? > Utc::now()
    {
        bail!("Revalidate all sources for this exact revision.")
    }
    let mut commit: Option<String> = None;
    for (source, fact) in revision.sources.iter().zip(&observation.sources) {
        validate_selector(&source.selector)?;
        if json_hash(&(&source.selector, &source.repository_scope))? != source.identity_hash
            || source.identity_hash != fact.identity_hash
            || source.content_hash != fact.original_content_hash
        {
            bail!("The decision source identity changed. Review this revision.")
        }
        validate_origin_in(db, project, &source.selector)?;
        if matches!(source.selector, KnowledgeSourceSelector::UserAssertion) {
            if fact.state != KnowledgeFreshness::UserAssertion
                || source.content_hash != hash_text("")
            {
                bail!("The user assertion is missing its unverified source label.")
            }
            continue;
        }
        if fact.state != KnowledgeFreshness::Verified
            || fact.observed_content_hash.as_ref() != Some(&source.content_hash)
        {
            bail!("The decision source is stale or unavailable. Recheck it or select another revision.")
        }
        if let KnowledgeSourceSelector::Repository { path, .. } = &source.selector {
            let proof = fact.committed_file_v1.as_ref().context(RECHECK)?;
            let scope = fact.checked_scope.as_ref().context(RECHECK)?;
            validate_selector(&KnowledgeSourceSelector::Repository {
                path: path.clone(),
                commit: proof.commit.clone(),
            })?;
            if !matches!(proof.mode.as_str(), "100644" | "100755")
                || !source
                    .repository_scope
                    .as_ref()
                    .is_some_and(|original| same_repository(original, scope))
                || commit
                    .as_ref()
                    .is_some_and(|current| current != &proof.commit)
            {
                bail!(RECHECK)
            }
            commit = Some(proof.commit.clone());
        } else if hash_text(&database_source_text_in(db, project, &source.selector)?)
            != source.content_hash
        {
            bail!("The complete source changed. Review and approve a new decision.")
        }
    }
    Ok(commit)
}

pub(super) struct Consumer {
    review_binding_id: Option<String>,
}

pub(super) fn consumer_in(
    db: &Connection,
    request: &KnowledgePreviewRequest,
    freezing: Option<&str>,
) -> Result<Consumer> {
    validate_task_knowledge_consumer_in(db, request)?;
    let KnowledgeConsumer::Task {
        task_id,
        parent_attempt_id,
        continuation,
        parent_binding_id,
    } = &request.consumer
    else {
        bail!("Decisions require an explicit task selection")
    };
    let scheduled: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_recipe_bindings WHERE task_id=?1 AND schedule_id IS NOT NULL)",
        [task_id], |row| row.get(0),
    )?;
    if scheduled {
        bail!("Scheduled tasks cannot select decisions.")
    }
    let (family, review_binding_id) = match (parent_attempt_id, continuation, parent_binding_id) {
        (None, None, None) => {
            let draft: bool = db.query_row(
                "SELECT lifecycle IN ('backlog','ready')
                   AND NOT EXISTS(SELECT 1 FROM profile_admissions WHERE probe_task_id=?1)
                 FROM tasks WHERE id=?1",
                [task_id],
                |row| row.get(0),
            )?;
            if !draft {
                bail!("Select a draft task or prepare the exact next run.")
            }
            (crate::workflow::task_family(db, task_id)?, None)
        }
        (Some(parent), Some(kind), Some(result)) => {
            let latest: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts a WHERE a.task_id=?1 AND a.id=?2
                 AND a.id=(SELECT id FROM attempts WHERE task_id=?1 AND id IS NOT ?3
                    ORDER BY created_at DESC,rowid DESC LIMIT 1)
                 AND NOT EXISTS(SELECT 1 FROM rework_intents WHERE parent_attempt_id=a.id))",
                params![task_id, parent, freezing],
                |row| row.get(0),
            )?;
            if !latest {
                bail!("The parent already continued or changed. Refresh the task.")
            }
            let review = crate::workflow::decision_parent_in(db, task_id, parent, kind, result)?;
            if let Some(id) = &review {
                if review_result_in(db, parent, id)? != *result {
                    bail!("The consumed review result changed. Refresh the task.")
                }
            }
            (crate::workflow::attempt_family(db, parent)?, review)
        }
        _ => bail!("Select an exact task continuation and parent result."),
    };
    if family != WorkflowFamily::Trip {
        bail!("Only TRIP tasks can use decisions. Attach this as an ordinary reference.")
    }
    Ok(Consumer { review_binding_id })
}

pub(super) fn evidence_in(
    db: &Connection,
    entry: &KnowledgeEntry,
    revision: &KnowledgeRevision,
    observation: &KnowledgeObservation,
    consumer: &Consumer,
) -> Result<KnowledgeDecisionEvidence> {
    if crate::workflow::start::restore_held(db)? {
        bail!("Resolve the database restore hold before using a decision.")
    }
    if entry.archived_at.is_some()
        || entry.approved_revision_id.as_ref() != Some(&revision.id)
        || revision.entry_id != entry.id
        || revision.content_hash
            != json_hash(&(
                &revision.title,
                &revision.statement,
                &revision.category,
                &revision.tags,
                &revision.sources,
            ))?
    {
        bail!("Decision withdrawn or superseded. Select a current approved revision.")
    }
    bounded(&revision.author, 128, "Decision author")?;
    let (event, approved_at): (String, String) = db.query_row(
        "SELECT e.id,e.created_at FROM knowledge_events e JOIN knowledge_revisions r
           ON r.id=e.revision_id AND r.entry_id=e.entry_id AND r.content_hash=?3 AND r.created_at=?4
         WHERE e.entry_id=?1 AND e.revision_id=?2 AND e.kind='approved'
           AND e.entry_version<=?5 AND length(trim(e.actor))>0
           AND e.id=(SELECT id FROM knowledge_events WHERE entry_id=?1 AND kind='approved'
              ORDER BY entry_version DESC LIMIT 1)
           AND (SELECT count(*) FROM knowledge_events WHERE entry_id=?1 AND revision_id=?2 AND kind='approved')=1",
        params![entry.id, revision.id, revision.content_hash, revision.created_at, entry.version],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?.context("The decision approval is missing or ambiguous. Review the revision.")?;
    bounded(&event, 128, "Approval event")?;
    let approved = time(&approved_at)?;
    if time(&revision.created_at)? > approved {
        bail!("Invalid approval provenance. Review the decision.")
    }
    let verified_commit = verified_sources_in(db, &entry.project_id, revision, observation)?;
    Ok(KnowledgeDecisionEvidence {
        project_id: entry.project_id.clone(),
        approval_event_id: event,
        approved_at,
        expires_at: expiry(approved, Utc::now())?.to_rfc3339(),
        author: if revision.author == "human_control" {
            "Human on this Mac".into()
        } else {
            revision.author.clone()
        },
        author_hash: hash_text(&revision.author),
        recipients: RECIPIENTS.map(str::to_owned).into(),
        sources: revision
            .sources
            .iter()
            .map(KnowledgeDecisionSource::from)
            .collect(),
        review_binding_id: consumer.review_binding_id.clone(),
        verified_commit,
    })
}

pub(super) fn marked(manifest: &KnowledgeManifest) -> bool {
    has_decisions(&manifest.request.selection)
        || manifest
            .preview
            .items
            .iter()
            .any(|item| item.decision.is_some() || item.selection.decision == DecisionUse::V1)
}

pub(super) fn validate_manifest_in(
    db: &Connection,
    attempt: &str,
    manifest: &KnowledgeManifest,
) -> Result<()> {
    bounded_json(manifest, MANIFEST_BYTES)?;
    let request = &manifest.request;
    let preview = &manifest.preview;
    validate_preview_request(request)?;
    bounded_json(preview, PREVIEW_RESPONSE_BYTES)?;
    let KnowledgeConsumer::Task { task_id, .. } = &request.consumer else {
        bail!("Missing decision task")
    };
    let KnowledgeManifestBinding::TaskAttempt { attempt_id } = &manifest.binding;
    let base: String = db
        .query_row(
            "SELECT a.base_revision FROM knowledge_manifests m JOIN attempts a ON a.id=m.attempt_id
         JOIN tasks t ON t.id=a.task_id AND t.project_id=m.project_id
         WHERE m.id=?1 AND m.attempt_id=?2 AND t.id=?3 AND m.project_id=?4 AND m.manifest_hash=?5
           AND (SELECT count(*) FROM knowledge_manifest_items WHERE manifest_id=m.id)=?6
           AND m.manifest_json=?7 AND m.created_at=?8",
            params![
                manifest.id,
                attempt,
                task_id,
                request.project_id,
                json_hash(manifest)?,
                request.selection.len(),
                serde_json::to_string(manifest)?,
                manifest.created_at
            ],
            |row| row.get(0),
        )
        .optional()?
        .context("The frozen decision record cannot be verified.")?;
    if attempt_id != attempt
        || request.project_id != manifest.project_id
        || !has_decisions(&request.selection)
        || request.selection.len() != preview.items.len()
        || request.selection.len() != manifest.sources.len()
        || hash_text(&preview.block) != preview.block_hash
        || preview.block_serialized_bytes != serde_json::to_vec(&preview.block)?.len()
        || preview.block_serialized_bytes > KNOWLEDGE_BLOCK_BYTES
        || preview_digest(&preview.items, &preview.block_hash)? != preview.effective_digest
        || task_preview_fingerprint(request, preview.clone())? != preview.fingerprint
    {
        bail!("The frozen decision scope or block changed.")
    }
    check_base(preview, &base)?;
    for (position, item) in preview.items.iter().enumerate() {
        let selection = &request.selection[position];
        let matches: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM knowledge_manifest_items i
             JOIN knowledge_revisions r ON r.id=i.revision_id AND r.entry_id=i.entry_id
             WHERE i.manifest_id=?1 AND i.position=?2 AND i.entry_id=?3 AND i.revision_id=?4 AND r.content_hash=?5)",
            params![manifest.id, position, selection.entry_id, selection.revision_id, item.content_hash],
            |row| row.get(0),
        )?;
        if !matches
            || json_hash(selection)? != json_hash(&item.selection)?
            || (selection.decision == DecisionUse::V1) != item.decision.is_some()
            || json_hash(&manifest.sources[position])? != item.source_identity_hash
        {
            bail!("The frozen selection or its source identity changed.")
        }
    }
    Ok(())
}

fn frozen_evidence_in(
    db: &Connection,
    manifest: &KnowledgeManifest,
    item: &KnowledgePreviewItem,
    frozen: &KnowledgeDecisionEvidence,
) -> Result<()> {
    let project = &manifest.project_id;
    let selection = &item.selection;
    let entry = entry_in(db, project, &selection.entry_id)?;
    if entry.archived_at.is_some()
        || entry.approved_revision_id.as_ref() != Some(&selection.revision_id)
    {
        bail!("Decision archived or superseded. Select another revision for the next run.")
    }
    let revision = knowledge_revision_in(db, project, &entry.id, &selection.revision_id)?;
    let observation = current_observation_in(db, project, &revision)?;
    if observation.fingerprint != selection.observation_fingerprint
        || item.content_hash != revision.content_hash
        || item.checked_at != observation.checked_at
    {
        bail!(RUN_CHANGED)
    }
    let consumer = Consumer {
        review_binding_id: frozen.review_binding_id.clone(),
    };
    let current = evidence_in(db, &entry, &revision, &observation, &consumer)?;
    if json_hash(&current)? != json_hash(frozen)? {
        bail!(RUN_CHANGED)
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrozenDecisionStatus {
    Frozen,
    Omitted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrozenDecisions {
    pub status: FrozenDecisionStatus,
    pub count: usize,
    pub frozen_at_millis: i64,
}

/// Historical metadata for one attempt, read only from the database. `None`
/// means the attempt has no decisions or its evidence cannot be trusted.
pub fn frozen_decisions_in(
    db: &Connection,
    project: &str,
    task: &str,
    attempt: &str,
) -> Result<Option<FrozenDecisions>> {
    match frozen_metadata_in(db, project, task, attempt) {
        Err(error) if !error.is::<rusqlite::Error>() => Ok(None),
        result => result,
    }
}

fn frozen_metadata_in(
    db: &Connection,
    project: &str,
    task: &str,
    attempt: &str,
) -> Result<Option<FrozenDecisions>> {
    let id: Option<String> = db
        .query_row(
            "SELECT id FROM knowledge_manifests WHERE attempt_id=?1 AND project_id=?2",
            [attempt, project],
            |row| row.get(0),
        )
        .optional()?;
    let Some(id) = id else { return Ok(None) };
    let manifest = scoped_manifest_in(db, project, task, attempt, &id)?;
    let frozen_at_millis = time(&manifest.created_at)?.timestamp_millis();
    if frozen_at_millis < 0 {
        bail!("Invalid decision timestamp")
    }
    let count = manifest
        .preview
        .items
        .iter()
        .filter(|item| {
            item.decision.is_some() && item.disposition == KnowledgeDisposition::Included
        })
        .count();
    Ok(Some(FrozenDecisions {
        status: if count == 0 {
            FrozenDecisionStatus::Omitted
        } else {
            FrozenDecisionStatus::Frozen
        },
        count,
        frozen_at_millis,
    }))
}

impl Store {
    pub fn knowledge_decision_receipts(
        &self,
        project: &str,
        task: &str,
        attempt: &str,
        manifest_id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<serde_json::Value> {
        if !(1..=32).contains(&limit) {
            bail!("Request between one and 32 decision receipt records.")
        }
        let mut connection = self.lock()?;
        let db = connection.transaction()?;
        project_scope_in(&db, project)?;
        let manifest = scoped_manifest_in(&db, project, task, attempt, manifest_id)?;
        Ok(serde_json::to_value(receipts::page_in(
            &db, project, task, attempt, &manifest, after, limit,
        )?)?)
    }

    pub fn knowledge_decision_status(
        &self,
        project: &str,
        task: &str,
        attempt: &str,
        manifest_id: &str,
    ) -> Result<serde_json::Value> {
        let db = self.lock()?;
        let scope = project_scope_in(&db, project)?;
        let manifest = scoped_manifest_in(&db, project, task, attempt, manifest_id)?;
        let (mut connection, observation) = if needs_repository(&manifest.preview) {
            drop(db);
            let observed = delivery::Observation::observe(scope.clone());
            let db = self.lock()?;
            if project_scope_in(&db, project)? != scope {
                bail!(RUN_CHANGED)
            }
            (db, Some(observed))
        } else {
            (db, None)
        };
        let db = connection.transaction()?;
        let active: bool = db.query_row(
            "SELECT archived_at IS NULL FROM tasks WHERE id=?1",
            [task],
            |row| row.get(0),
        )?;
        // Keep this explicit status read bounded. More groups require the receipt endpoint.
        let history = receipts::page_in(&db, project, task, attempt, &manifest, None, 1)?;
        let statuses: Vec<_> = manifest
            .preview
            .items
            .iter()
            .enumerate()
            .filter_map(|(position, item)| {
                let frozen = item.decision.as_ref()?;
                let reason = if !active {
                    Some("This task is archived.".to_owned())
                } else if frozen.verified_commit.is_some()
                    && frozen.verified_commit.as_deref()
                        != observation.as_ref().and_then(delivery::Observation::head)
                {
                    Some(RUN_CHANGED.to_owned())
                } else {
                    frozen_evidence_in(&db, &manifest, item, frozen)
                        .err()
                        .map(|error| error.to_string())
                };
                let delivery = history.for_item(position, item.disposition);
                Some(serde_json::json!({
                    "position":position,"delivery":delivery,
                    "entry_id":item.selection.entry_id, "revision_id":item.selection.revision_id,
                    "disposition":item.disposition, "checked_at":item.checked_at,
                    "approved_at":frozen.approved_at, "expires_at":frozen.expires_at,
                    "current":reason.is_none(), "reason":reason,
                }))
            })
            .collect();
        let result = serde_json::json!({"manifest_id":manifest.id,"items":statuses,
                "delivery":history.delivery,"partial":history.partial});
        bounded_json(&result, PREVIEW_RESPONSE_BYTES)?;
        Ok(result)
    }
}

fn scoped_manifest_in(
    db: &Connection,
    project: &str,
    task: &str,
    attempt: &str,
    manifest_id: &str,
) -> Result<KnowledgeManifest> {
    bounded(task, 128, "Task ID")?;
    bounded(attempt, 128, "Attempt ID")?;
    bounded(manifest_id, 128, "Manifest ID")?;
    let raw: String = db
        .query_row(
            "SELECT m.manifest_json FROM knowledge_manifests m JOIN attempts a ON a.id=m.attempt_id
         JOIN tasks t ON t.id=a.task_id AND t.project_id=m.project_id
         WHERE m.id=?1 AND m.project_id=?2 AND t.id=?3 AND a.id=?4
           AND length(CAST(m.manifest_json AS BLOB))<=?5",
            params![manifest_id, project, task, attempt, MANIFEST_BYTES],
            |row| row.get(0),
        )
        .optional()?
        .context("The decision manifest is unavailable in this task.")?;
    let manifest = serde_json::from_str(&raw)?;
    validate_manifest_in(db, attempt, &manifest)?;
    Ok(manifest)
}
