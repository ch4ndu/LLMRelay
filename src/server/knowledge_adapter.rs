use super::{
    KnowledgeBytes, KnowledgeCommand, KnowledgeCommandResult, KnowledgeObservation, KnowledgeRead,
};
use crate::store::Store;
use anyhow::{anyhow, Result};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;

pub(super) fn parse_knowledge_body<T: serde::de::DeserializeOwned>(
    body: &[u8],
) -> Result<T, Response> {
    serde_json::from_slice(body).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error":"Review the knowledge request and try again."
            })),
        )
            .into_response()
    })
}

pub(super) fn knowledge_mutation_error(
    status: StatusCode,
    operation_id: &str,
    outcome_unknown: bool,
) -> Response {
    let error = if outcome_unknown {
        "The knowledge request outcome is unavailable. Refresh and check its outcome before retrying."
    } else if status == StatusCode::SERVICE_UNAVAILABLE {
        "The knowledge request was not started. Try again when the service can accept work."
    } else {
        "The knowledge request was refused. Refresh and review the exact knowledge selection before saving again."
    };
    (
        status,
        Json(serde_json::json!({
            "error":error, "operation_id":operation_id, "outcome_unknown":outcome_unknown
        })),
    )
        .into_response()
}

pub(super) fn knowledge_response(
    limit: usize,
    operation_id: Option<&str>,
    result: KnowledgeBytes,
) -> Response {
    let result = match result {
        Ok(bytes) if bytes.len() > limit => Err((
            anyhow!(
                "The knowledge response is too large; narrow the search or open one exact revision"
            ),
            true,
        )),
        result => result,
    };
    match (result, operation_id) {
        (Ok(bytes), _) => ([(header::CONTENT_TYPE, "application/json")], bytes).into_response(),
        (Err((error, after_work)), Some(id)) => {
            // Validation and ownership errors precede commit. A failed commit or
            // unreadable receipt can leave the exact operation unconfirmed.
            let outcome_unknown = after_work || error.is::<serde_json::Error>()
                || matches!(error.downcast_ref::<rusqlite::Error>(), Some(sqlite)
                    if !matches!(sqlite, rusqlite::Error::QueryReturnedNoRows));
            knowledge_mutation_error(StatusCode::CONFLICT, id, outcome_unknown)
        }
        (Err((error, _)), None) => (StatusCode::CONFLICT, Json(serde_json::json!({
            "error":format!("Review the project knowledge selection, refresh its preview and try again. {error:#}")
        }))).into_response(),
    }
}

pub(super) fn knowledge_read_limit(read: &KnowledgeRead) -> usize {
    match read {
        KnowledgeRead::Manifest { .. } => crate::knowledge::MANIFEST_BYTES,
        KnowledgeRead::Revision { .. } | KnowledgeRead::Source { .. } => {
            crate::knowledge::REVISION_DETAIL_BYTES
        }
        _ => crate::knowledge::PREVIEW_RESPONSE_BYTES,
    }
}

pub(super) fn knowledge_read_bytes(
    store: &Store,
    project: &str,
    read: KnowledgeRead,
    limit: usize,
) -> Result<Vec<u8>> {
    Ok(match read {
        KnowledgeRead::Search { search } => {
            serde_json::to_vec(&store.knowledge_search(project, &search)?)?
        }
        KnowledgeRead::Entry { entry_id } => {
            serde_json::to_vec(&store.knowledge_entry(project, &entry_id)?)?
        }
        KnowledgeRead::Revision {
            entry_id,
            revision_id,
        } => serde_json::to_vec(&store.knowledge_revision(project, &entry_id, &revision_id)?)?,
        KnowledgeRead::Source {
            entry_id,
            revision_id,
            index,
        } => {
            serde_json::to_vec(&store.knowledge_source(project, &entry_id, &revision_id, index)?)?
        }
        KnowledgeRead::History {
            entry_id,
            after_version,
        } => serde_json::to_vec(&store.knowledge_history(project, &entry_id, after_version)?)?,
        KnowledgeRead::Freshness {
            entry_id,
            revision_id,
        } => bounded_freshness(
            store.knowledge_freshness(project, &entry_id, &revision_id)?,
            limit,
        )?,
        KnowledgeRead::Manifest { manifest_id } => {
            serde_json::to_vec(&store.knowledge_manifest(project, &manifest_id)?)?
        }
        KnowledgeRead::DecisionStatus {
            task_id,
            attempt_id,
            manifest_id,
        } => serde_json::to_vec(&store.knowledge_decision_status(
            project,
            &task_id,
            &attempt_id,
            &manifest_id,
        )?)?,
        KnowledgeRead::DecisionReceipts {
            task_id,
            attempt_id,
            manifest_id,
            after,
            limit,
        } => serde_json::to_vec(&store.knowledge_decision_receipts(
            project,
            &task_id,
            &attempt_id,
            &manifest_id,
            after.as_deref(),
            limit,
        )?)?,
    })
}

fn bounded_freshness(
    mut observation: KnowledgeObservation,
    limit: usize,
) -> serde_json::Result<Vec<u8>> {
    let full = serde_json::to_vec(&observation)?;
    if full.len() <= limit || observation.sources.is_empty() {
        return Ok(full);
    }
    drop(full);
    let sources_omitted = observation.sources.len();
    // The fingerprint still identifies the complete observation.
    observation.sources.clear();
    #[derive(Serialize)]
    struct CompactFreshness {
        #[serde(flatten)]
        observation: KnowledgeObservation,
        sources_omitted: usize,
    }
    serde_json::to_vec(&CompactFreshness {
        observation,
        sources_omitted,
    })
}

impl KnowledgeCommand {
    pub(super) fn operation_id(&self) -> &str {
        match self {
            Self::Mutate { request } => &request.operation_id,
            Self::Revalidate { operation_id, .. } => operation_id,
        }
    }

    pub(super) fn execute(self, store: &Store) -> KnowledgeBytes {
        let actor = crate::domain::KnowledgeUserActor {
            user_id: "human_control".into(),
        };
        match self {
            KnowledgeCommand::Mutate { request } => {
                let entry = store
                    .knowledge_mutate(&actor, &request)
                    .map_err(|error| (error, false))?;
                serde_json::to_vec(&KnowledgeCommandResult {
                    operation_id: &request.operation_id,
                    result: entry,
                })
                .map_err(|error| (error.into(), true))
            }
            KnowledgeCommand::Revalidate {
                decision,
                project_id,
                operation_id,
                entry_id,
                revision_id,
                expected_version,
                expected_observation,
            } => {
                let observation = store
                    .knowledge_revalidate_for_use(
                        &actor,
                        &project_id,
                        &operation_id,
                        &entry_id,
                        &revision_id,
                        expected_version,
                        &expected_observation,
                        decision,
                    )
                    .map_err(|error| (error, false))?;
                if observation.revision_id != revision_id {
                    return Err((
                        anyhow!("The committed observation does not match the requested revision"),
                        true,
                    ));
                }
                let full = serde_json::to_vec(&KnowledgeCommandResult {
                    operation_id: &operation_id,
                    result: &observation,
                })
                .map_err(|error| (error.into(), true))?;
                if full.len() <= crate::knowledge::PREVIEW_RESPONSE_BYTES {
                    return Ok(full);
                }
                serde_json::to_vec(&serde_json::json!({
                    "kind":"revalidation_confirmed",
                    "operation_id":operation_id,
                    "project_id":project_id,
                    "entry_id":entry_id,
                    "revision_id":observation.revision_id,
                    "fingerprint":observation.fingerprint,
                }))
                .map_err(|error| (error.into(), true))
            }
        }
    }
}
