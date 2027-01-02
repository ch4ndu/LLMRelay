use super::{
    agy_startup, command_features, execute_command, execute_operation, knowledge_read_bytes,
    knowledge_read_limit, knowledge_response, operation_features, parse_knowledge_body,
    read_diagnostics, read_role_preparations, require_feature, require_knowledge_feature,
    runtime_bindings_bytes, web_operation_response, ActivityQuery, KnowledgeCommand,
    KnowledgeReadRequest, ModelCatalogQuery, OperationSource, StateSnapshot, WebOperation,
};
use crate::control::DesktopRequest;
use crate::operations::Application;
use crate::protocol;
use crate::store::Store;
use crate::workflow::board;
use anyhow::Result;
use axum::extract::Query;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};

mod application_reads;
mod inspection;
mod mobile;

pub(crate) use application_reads::decide_reads;

pub(crate) fn desktop_state(app: &Application, access: Result<()>) -> Result<Value> {
    let verified = app.scheduler.folders.verified(&app.store)?;
    let snapshot = crate::workflow::state_with_chat(&app.store, Some((access, &verified)))?;
    let (observation, notices) = crate::delivery::target::notice::desktop(&app.store, &snapshot.0);
    let stamp = board::display_stamp(
        app.service_boot_id(),
        &snapshot.0,
        board::BoardRead::Complete,
    );
    let mut state = paired_state(app.service_boot_id(), snapshot)?;
    if let Some(stamp) = stamp {
        state["display_stamp"] = stamp.into();
    }
    if let Some(observation) = observation {
        state["target_observation"] = observation.into();
    }
    if !notices.is_empty() {
        state["target_notices"] = serde_json::to_value(notices)?;
    }
    crate::chat::apply_observation_status(&app.chats, &mut state["chat"])?;
    Ok(state)
}

pub(crate) fn paired_state(
    incarnation: &str,
    (mut state, mut counts): (crate::domain::AppStateDto, Value),
) -> Result<Value> {
    // The compact query puts all active messages first, in page order.
    // If an attempt has more active messages than visible rows, every
    // visible row for it is part of the active prefix.
    let mut prefixes = std::collections::HashMap::new();
    for message in &state.guidance {
        let attempt = message["attempt_id"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Missing guidance attempt"))?;
        let id = message["id"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Missing guidance id"))?;
        let prefix = prefixes.entry(attempt).or_insert((0_u64, id));
        prefix.0 += 1;
        prefix.1 = id;
    }
    for task in &state.tasks {
        let Some(attempt) = task.active_attempt.as_ref().and_then(|a| a["id"].as_str()) else {
            continue;
        };
        let Some(&(visible, last)) = prefixes.get(attempt) else {
            continue;
        };
        if counts[attempt]["active"]
            .as_u64()
            .is_some_and(|total| total > visible)
        {
            let filters = serde_json::to_value(crate::domain::EvidencePageRequest {
                kind: "active".into(),
                revision: state.revision.clone(),
                project_id: task.project_id.clone(),
                task_id: Some(task.id.clone()),
                attempt_id: Some(attempt.to_owned()),
                cursor: None,
            })?;
            counts[attempt]["active_cursor"] = Value::String(crate::workflow::history_cursor(
                incarnation,
                state.revision.parse()?,
                &filters,
                vec![visible.to_string(), last.to_owned()],
            )?);
        }
    }
    let mut table = std::collections::BTreeMap::new();
    for setup in &mut state.trip_setups {
        let mut ids = Vec::new();
        let mut hints = Vec::new();
        let rows = setup
            .as_object_mut()
            .and_then(|s| s.remove("runtime_admissions"))
            .ok_or_else(|| anyhow::anyhow!("Missing project verification"))?;
        for mut row in serde_json::from_value::<Vec<Value>>(rows)? {
            let id = row["id"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Missing verification id"))?
                .to_owned();
            if let Some(probes) = row["probes"].as_array_mut() {
                for probe in probes {
                    if let Some(hint) = probe.as_object_mut().and_then(|p| p.remove("carried_to")) {
                        hints.push(json!({"id":id,"role":probe["role"],"carried_to":hint}));
                    }
                }
            }
            ids.push(id.clone());
            if table.get(&id).is_some_and(|prior| prior != &row) {
                anyhow::bail!("Verification evidence changed")
            }
            table.insert(id, row);
        }
        setup["runtime_admission_ids"] = json!(ids);
        setup["reuse_hints"] = json!(hints);
    }
    let mut snapshot = serde_json::to_value(StateSnapshot {
        incarnation: incarnation.to_owned(),
        state,
    })?;
    snapshot["runtime_admissions"] = json!(table.into_values().collect::<Vec<_>>());
    snapshot["guidance_counts"] = counts;
    Ok(snapshot)
}

pub(crate) fn authenticated(
    app: &Application,
    features: &[String],
    request: DesktopRequest,
    peer: crate::control::DesktopPeer<'_>,
) -> Response {
    if request.path == "/desktop/mobile" && request.method == "POST" {
        return mobile::admin(app, peer, request);
    }
    if request.path == "/api/state" && request.method == "GET" && request.body.is_null() {
        return read_result(
            desktop_state(app, crate::chat::available(app)),
            StatusCode::INTERNAL_SERVER_ERROR,
        );
    }
    if request.path == "/api/chat-plan/status" {
        if request.method != "POST" || !request.body.is_object() {
            return invalid_request();
        }
        for feature in [protocol::DESKTOP_FEATURE, protocol::MULTI_WORKFLOW_FEATURE] {
            if let Err(response) = require_feature(features, feature) {
                return response;
            }
        }
        let Ok(query) = serde_json::from_value(request.body) else {
            return invalid_request();
        };
        return read_result(
            crate::workflow::chat_plans::read(app, &query),
            StatusCode::CONFLICT,
        );
    }
    if request.path == "/api/history/evidence" {
        if request.method != "POST" || !request.body.is_object() {
            return invalid_request();
        }
        if let Err(response) = require_feature(features, protocol::DESKTOP_FEATURE) {
            return response;
        }
        let Ok(query) = serde_json::from_value(request.body) else {
            return invalid_request();
        };
        return read_result(
            crate::workflow::evidence_page(&app.store, app.service_boot_id(), query),
            StatusCode::CONFLICT,
        );
    }
    if request.path.starts_with("/api/delivery/") {
        if request.method != "POST" || !request.body.is_object() {
            return invalid_request();
        }
        if let Err(response) = require_feature(features, protocol::DESKTOP_FEATURE) {
            return response;
        }
        return match crate::delivery::request(app,&request.path,request.body) {
            Ok(value)=>Json(value).into_response(),
            Err(_)=>error(StatusCode::CONFLICT,"Delivery could not be confirmed. Refresh the result and review the current operation."),
        };
    }
    if request.path.starts_with("/api/chat/") {
        if request.method != "POST" || !request.body.is_object() {
            return invalid_request();
        }
        let native = request.path == "/api/chat/native-review"
            || (request.path == "/api/chat/command" && crate::chat::native_command(&request.body))
            || (request.path == "/api/chat/terminal"
                && (request.body["kind"] == "input" || !request.body["expected_job"].is_null()));
        if native {
            if let Err(response) = require_feature(features, protocol::NATIVE_CHAT_FEATURE) {
                return response;
            }
        }
        let operation_id = if request.path == "/api/chat/command" {
            let Some(id) = request.body["operation_id"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 128)
            else {
                return invalid_request();
            };
            Some(id.to_owned())
        } else {
            None
        };
        return match crate::chat::request(app, peer, &request.path, request.body) {
            Ok(value) => Json(value).into_response(),
            Err(cause) => {
                if let Some(id) = operation_id {
                    let refusal = cause.downcast_ref::<crate::chat::Refused>();
                    let held = cause
                        .downcast_ref::<crate::workspace::cleanup::HeldRegistration>()
                        .map(ToString::to_string);
                    let message = refusal.map_or(
                        "Chat could not confirm the outcome. Refresh and check the result before continuing.",
                        |r| r.0,
                    );
                    return super::checked_operation_error_response(
                        StatusCode::CONFLICT,
                        &id,
                        refusal.is_none(),
                        false,
                        held.as_deref().unwrap_or(message),
                    );
                }
                if cause.is::<rusqlite::Error>() || cause.is::<std::io::Error>() {
                    return error(
                        StatusCode::CONFLICT,
                        "Chat is unavailable. Refresh and check the session.",
                    );
                }
                error(StatusCode::CONFLICT, &cause.to_string())
            }
        };
    }
    if request.method == "POST"
        && (matches!(
            request.path.as_str(),
            "/api/workspace/preview"
                | "/api/workspace/branches"
                | "/api/workspace/chat-review"
                | "/api/workspace/rounds"
                | "/api/workspace/cleanup-preview"
        ) || (request.path == "/api/command"
            && matches!(
                request.body["kind"].as_str(),
                Some(
                    "approve_workspace_setup"
                        | "set_delivery_repository"
                        | "set_starting_branch"
                        | "resume_review_commit"
                        | "cleanup_workspace"
                        | "set_capacity"
                        | "set_provider_capacity"
                )
            )))
    {
        if let Err(response) = require_feature(features, protocol::DESKTOP_FEATURE) {
            return response;
        }
        if let Err(response) = require_feature(features, protocol::WORKSPACE_SETUP_FEATURE) {
            return response;
        }
        if request.path == "/api/workspace/cleanup-preview" {
            let input = match typed(request.body) {
                Ok(input) => input,
                Err(response) => return response,
            };
            return read_result(
                crate::workspace::cleanup::preview(app, input),
                StatusCode::CONFLICT,
            );
        }
        if request.body["kind"] == "cleanup_workspace"
            && !crate::workspace::cleanup::valid_command(&request.body)
        {
            return invalid_request();
        }
        if request.body["kind"] == "set_capacity"
            && (request.body.as_object().is_none_or(|body| body.len() != 5)
                || request.body.get("project_id").is_none())
        {
            return invalid_request();
        }
        if request.body["kind"] == "set_provider_capacity"
            && request.body.as_object().is_none_or(|body| body.len() != 6)
        {
            return invalid_request();
        }
        if request.path == "/api/workspace/rounds" {
            let input = match typed(request.body) {
                Ok(input) => input,
                Err(response) => return response,
            };
            return read_result(
                crate::delivery::round::read(&app.store, &app.paths.artifacts, input),
                StatusCode::CONFLICT,
            );
        }
        if request.path == "/api/workspace/branches" {
            let input = match typed(request.body) {
                Ok(input) => input,
                Err(response) => return response,
            };
            return read_result(
                crate::workspace::branch::list(&app.store, input),
                StatusCode::CONFLICT,
            );
        }
        if request.path == "/api/workspace/chat-review" {
            let Some(input) = crate::workspace::chat::Request::parse(request.body) else {
                return invalid_request();
            };
            return match crate::workspace::chat::review(&app.store, input) {
                Ok(review) => Json(review).into_response(),
                Err(_) => error(
                    StatusCode::CONFLICT,
                    "The project changed or is unavailable. Refresh and review the selection.",
                ),
            };
        }
        if request.path == "/api/workspace/preview" {
            let input = match typed(request.body) {
                Ok(input) => input,
                Err(response) => return response,
            };
            return read_result(
                crate::workspace::preview_setup(&app.store, input),
                StatusCode::CONFLICT,
            );
        }
        if request.body["kind"] == "resume_review_commit"
            && !crate::delivery::round::valid_resume(&request.body)
        {
            return invalid_request();
        }
        if matches!(
            request.body["kind"].as_str(),
            Some("set_starting_branch" | "set_delivery_repository")
        ) && request.body.as_object().is_none_or(|body| body.len() != 5)
        {
            return invalid_request();
        }
        if request.body["kind"] == "approve_workspace_setup"
            && !crate::workspace::setup::valid_approval(&request.body)
        {
            return invalid_request();
        }
        return match typed(request.body) {
            Ok(
                command @ (crate::domain::HumanCommand::ApproveWorkspaceSetup { .. }
                | crate::domain::HumanCommand::ResumeReviewCommit { .. }
                | crate::domain::HumanCommand::CleanupWorkspace { .. }
                | crate::domain::HumanCommand::SetCapacity { .. }
                | crate::domain::HumanCommand::SetProviderCapacity { .. }
                | crate::domain::HumanCommand::SetStartingBranch { .. }
                | crate::domain::HumanCommand::SetDeliveryRepository { .. }),
            ) => execute_command(app, &command),
            _ => invalid_request(),
        };
    }
    dispatch(app, features, request)
}

// Native admission already holds the blocking permit. Never re-enter an HTTP handler here.
pub(crate) fn dispatch(
    app: &Application,
    features: &[String],
    request: DesktopRequest,
) -> Response {
    let response = match request.method.as_str() {
        "GET" if request.body.is_null() => read(app, features, &request.path),
        "POST" if request.body.is_object() => post_json(app, features, &request.path, request.body),
        "GET" | "POST" => Err(invalid_request()),
        _ => Err(error(
            StatusCode::METHOD_NOT_ALLOWED,
            "Unsupported desktop method",
        )),
    };
    response.unwrap_or_else(|response| response)
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error":message}))).into_response()
}

fn invalid_request() -> Response {
    error(
        StatusCode::BAD_REQUEST,
        "Invalid desktop request. Refresh and review the selection.",
    )
}

fn board_refusal(refusal: board::PageRefusal) -> Response {
    match refusal {
        board::PageRefusal::Invalid => invalid_request(),
        board::PageRefusal::Changed => error(
            StatusCode::CONFLICT,
            "The board changed. Refresh to see the current state.",
        ),
        board::PageRefusal::Unavailable => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The board could not be read. Refresh to try again.",
        ),
    }
}

fn unsupported() -> Response {
    error(
        StatusCode::NOT_FOUND,
        "This action is unavailable in the desktop app.",
    )
}

fn query<T: DeserializeOwned>(uri: &Uri) -> Result<T, Response> {
    Query::<T>::try_from_uri(uri)
        .map(|q| q.0)
        .map_err(|_| invalid_request())
}

fn segment(encoded: &str) -> Result<String, Response> {
    let mut bytes = encoded.bytes();
    let mut decoded = Vec::with_capacity(encoded.len());
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let mut digit = || {
                bytes
                    .next()
                    .and_then(|b| char::from(b).to_digit(16))
                    .ok_or_else(invalid_request)
            };
            decoded.push((digit()? * 16 + digit()?) as u8);
        } else {
            decoded.push(byte);
        }
    }
    let value = String::from_utf8(decoded).map_err(|_| invalid_request())?;
    if matches!(value.as_str(), "" | "." | "..")
        || value.contains(['/', '\\'])
        || value.chars().any(char::is_control)
    {
        return Err(invalid_request());
    }
    Ok(value)
}

fn read_result<T: Serialize>(value: Result<T>, status: StatusCode) -> Response {
    match value {
        Ok(value) => Json(value).into_response(),
        Err(cause) => error(status, &format!("{cause:#}")),
    }
}

fn read(app: &Application, features: &[String], path: &str) -> Result<Response, Response> {
    use crate::workflow;

    if !path.starts_with("/api/") || path.contains('#') {
        return Err(unsupported());
    }
    let uri: Uri = path.parse().map_err(|_| invalid_request())?;
    let store = &app.store;
    let boot = app.service_boot_id();
    let parts: Vec<_> = uri
        .path()
        .strip_prefix("/api/")
        .ok_or_else(unsupported)?
        .splitn(7, '/')
        .collect();
    Ok(match parts.as_slice() {
        ["state"] => read_result(
            workflow::state(store).map(|state| StateSnapshot {
                incarnation: boot.to_owned(),
                state,
            }),
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
        ["desktop-target"] => {
            require_feature(features, protocol::DESKTOP_TARGET_FEATURE)?;
            let activation = query(&uri)?;
            match app.desktop_target(&activation) {
                Ok(target) => Json(target).into_response(),
                Err(_) => error(
                    StatusCode::CONFLICT,
                    "Attention could not be revalidated. Refresh and try again.",
                ),
            }
        }
        ["restart-preview"] => {
            read_result(app.restart_preview(), StatusCode::INTERNAL_SERVER_ERROR)
        }
        ["compatibility"] => super::compatibility_response(app, "status", Value::Null),
        ["model-catalog"] => {
            let request: ModelCatalogQuery = query(&uri)?;
            request.validate()?;
            Json(crate::model_catalog::read(&request.provider)).into_response()
        }
        ["providers", "agy", "installation"] => Json(crate::providers::agy::inspect(
            &store.compatibility_bundles,
            &app.supervisor,
        ))
        .into_response(),
        ["providers", "agy", "models"] => {
            Json(crate::providers::agy::models(&store.compatibility_bundles)).into_response()
        }
        ["providers", "agy", "sessions", session, epoch, "startup"] => {
            agy_startup(app, &segment(session)?, &segment(epoch)?)
        }
        ["tasks", id, "content"] => read_result(
            workflow::task_content(store, &segment(id)?),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        ["projects", id, "role-preparations"] => {
            let project_id = segment(id)?;
            read_result(
                std::env::current_exe()
                    .map_err(anyhow::Error::from)
                    .and_then(|executable| {
                        workflow::project_role_preparations(
                            store,
                            &project_id,
                            &app.hooks,
                            &app.paths.role_socket,
                            &executable,
                        )
                    }),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
        }
        ["tasks", id, "role-preparations"] => read_result(
            read_role_preparations(app, &segment(id)?),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        ["tasks", id, "guidance-reauthorization"] => read_result(
            crate::trip::guidance_reauthorization_preview(store, &segment(id)?),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        ["tasks", id, "activity"] => {
            require_feature(features, protocol::TASK_INTERACTIONS_FEATURE)?;
            let request: ActivityQuery = query(&uri)?;
            read_result(
                workflow::task_activity(store, &segment(id)?, request.cursor.as_deref()),
                StatusCode::CONFLICT,
            )
        }
        ["history", "search"] => {
            require_feature(features, protocol::HISTORY_INSIGHTS_FEATURE)?;
            read_result(
                workflow::history_search(store, query(&uri)?, boot),
                StatusCode::CONFLICT,
            )
        }
        ["history", "source"] => {
            require_feature(features, protocol::HISTORY_INSIGHTS_FEATURE)?;
            match workflow::historical_source(store, &query(&uri)?) {
                Ok(None) => error(
                    StatusCode::NOT_FOUND,
                    "This exact historical source is unavailable. Refresh the search results.",
                ),
                result => read_result(result, StatusCode::CONFLICT),
            }
        }
        ["history", "usage"] => {
            require_feature(features, protocol::HISTORY_INSIGHTS_FEATURE)?;
            read_result(
                workflow::usage_comparisons(store, query(&uri)?, boot),
                StatusCode::CONFLICT,
            )
        }
        ["history", "comparisons"] => {
            require_feature(features, protocol::WORKFLOW_COMPARISONS_FEATURE)?;
            read_result(
                crate::comparisons::workflow_comparisons(store, query(&uri)?, boot),
                StatusCode::CONFLICT,
            )
        }
        ["history", "comparisons", "evidence"] => {
            require_feature(features, protocol::WORKFLOW_COMPARISONS_FEATURE)?;
            read_result(
                crate::comparisons::comparison_evidence(store, query(&uri)?, boot),
                StatusCode::CONFLICT,
            )
        }
        ["diagnostics"] => read_diagnostics(app)
            .map_err(|cause| error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{cause:#}")))?,
        ["diagnostics", "runtime-bindings"] => runtime_bindings_bytes(app)
            .map(IntoResponse::into_response)
            .map_err(|cause| error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{cause:#}")))?,
        _ => return Err(unsupported()),
    })
}

fn typed<T: DeserializeOwned>(body: Value) -> Result<T, Response> {
    serde_json::from_value(body).map_err(|_| {
        error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Review the request fields and try again.",
        )
    })
}

fn post_json(
    app: &Application,
    features: &[String],
    path: &str,
    body: Value,
) -> Result<Response, Response> {
    match path {
        "/api/state/board" => {
            require_feature(features, protocol::DESKTOP_FEATURE)?;
            board::page(&app.store, app.service_boot_id(), body)
                .map(|page| Json(page).into_response())
                .map_err(board_refusal)
        }
        "/api/task-reports/read" => Ok(read_result(
            crate::store::task_reports::read(&app.store, typed(body)?),
            StatusCode::CONFLICT,
        )),
        "/api/compatibility/refresh"
        | "/api/compatibility/import"
        | "/api/compatibility/settings" => Ok(super::compatibility_response(
            app,
            &path["/api/compatibility/".len()..],
            body,
        )),
        "/api/command" => {
            let command = typed(body)?;
            if matches!(command, crate::domain::HumanCommand::ApproveWorkspaceSetup { .. }
                | crate::domain::HumanCommand::ResumeReviewCommit { .. }
                | crate::domain::HumanCommand::CleanupWorkspace { .. }
                | crate::domain::HumanCommand::SetCapacity { .. }
                | crate::domain::HumanCommand::SetProviderCapacity { .. }
                | crate::domain::HumanCommand::SetStartingBranch { .. } | crate::domain::HumanCommand::SetDeliveryRepository { .. }) {
                return Err(unsupported());
            }
            command_features(features, &command)?;
            Ok(execute_command(app, &command))
        }
        "/api/operation" => operation(app, features, body),
        "/api/history/restarts" => {
            require_feature(features, protocol::DESKTOP_FEATURE)?;
            Ok(read_result(
                crate::workflow::restart_history_page(
                    &app.store, &app.paths.root_key(), app.service_boot_id(), typed(body)?,
                ),
                StatusCode::CONFLICT,
            ))
        }
        "/api/restart/receipt" => {
            require_feature(features, protocol::DESKTOP_FEATURE)?;
            require_review_objects(&body["reviews"])?;
            Ok(read_result(app.restart_receipt_page(typed(body)?), StatusCode::CONFLICT))
        }
        "/api/ledger/read" => Ok(read_result(
            crate::ledger::read(&app.store, typed(body)?), StatusCode::CONFLICT,
        )),
        "/api/ledger/lessons" | "/api/ledger/memory" => {
            require_feature(features, protocol::DESKTOP_FEATURE)?;
            let bytes = serde_json::to_vec(&body).map_err(|_| invalid_request())?;
            if bytes.len() > 32 * 1024 {
                return Err(error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Shorten the search or select fewer lessons. The limit is 32 KiB.",
                ));
            }
            if path == "/api/ledger/lessons" {
                let query = typed(body)?;
                return crate::ledger::lessons(&app.store, query)
                    .map(|value| Json(value).into_response())
                    .map_err(|_| {
                        error(
                            StatusCode::CONFLICT,
                            "Lessons are unavailable or have changed. Refresh the project and try again.",
                        )
                    });
            }
            let command: crate::ledger::MemoryCommand = typed(body)?;
            if uuid::Uuid::parse_str(&command.operation_id).is_err() {
                return Err(invalid_request());
            }
            Ok(memory_change(&app.store, &command))
        }
        "/api/ledger/correction" => Ok(read_result(
            crate::ledger::correct(&app.store, &typed(body)?), StatusCode::UNPROCESSABLE_ENTITY,
        )),
        "/api/project-inspection" => inspection::read(&app.store, typed(body)?)
            .map(|value| Json(value).into_response())
            .map_err(|_| error(StatusCode::CONFLICT,
                "Couldn’t check this project or preview the guide. Refresh the project and choose a committed text file.")),
        "/api/snapshot-diff" | "/api/accepted-patch" | "/api/accepted-files" => {
            use crate::snapshot::comparison::{read, View};
            let mut body = body;
            let view = if path == "/api/accepted-files" {
                if body.get("index").and_then(Value::as_u64).is_none() {
                    return Err(error(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "Choose a starting point for the saved files.",
                    ));
                }
                View::AcceptedFiles
            } else if path == "/api/accepted-patch" {
                if body.get("index").is_some() {
                    return Err(error(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "Save all changes together.",
                    ));
                }
                View::AcceptedPatch
            } else if let Some(id) = body.as_object_mut().and_then(|b| b.remove("review_snapshot_id")) {
                View::SinceReview(typed(id)?)
            } else {
                View::Comparison
            };
            read(&app.store, &app.paths.artifacts, typed(body)?, view)
                .map(|value| Json(value).into_response())
                .map_err(|_| error(StatusCode::CONFLICT,
                    "These saved changes could not be verified. Refresh the ticket and reopen the comparison."))
        }
        "/api/permission-coverage" => {
            require_feature(features, protocol::TASK_INTERACTIONS_FEATURE)?;
            Ok(read_result(
                crate::permissions::coverage_preview(&app.store, &typed(body)?),
                StatusCode::CONFLICT,
            ))
        }
        "/api/knowledge/read" | "/api/knowledge/preview" | "/api/knowledge/command" => {
            require_knowledge_feature(features)?;
            knowledge(&app.store, path, body)
        }
        _ => Err(unsupported()),
    }
}

fn memory_change(store: &Store, command: &crate::ledger::MemoryCommand) -> Response {
    match crate::ledger::change_memory(store, command) {
        Ok(result) => Json(result).into_response(),
        Err(cause) => {
            // A database or saved receipt failure can prevent us from confirming a prior write.
            let unknown = store.connection.is_poisoned()
                || cause.is::<serde_json::Error>()
                || cause
                    .downcast_ref::<rusqlite::Error>()
                    .is_some_and(|error| !matches!(error, rusqlite::Error::QueryReturnedNoRows));
            let message = if unknown {
                "Refresh Lessons and check the outcome before retrying this memory change."
            } else {
                "AgentPane refused the memory change. Refresh Lessons and check the project and selection."
            };
            super::checked_operation_error_response(
                StatusCode::CONFLICT,
                &command.operation_id,
                unknown,
                false,
                message,
            )
        }
    }
}

fn knowledge(store: &Store, path: &str, body: Value) -> Result<Response, Response> {
    use crate::knowledge::{PREVIEW_REQUEST_BYTES, PREVIEW_RESPONSE_BYTES};

    let bytes = serde_json::to_vec(&body).map_err(|_| invalid_request())?;
    if bytes.len() > PREVIEW_REQUEST_BYTES {
        return Err(error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Shorten the input or select fewer entries. Knowledge requests allow at most 32 KiB.",
        ));
    }
    Ok(match path {
        "/api/knowledge/read" => {
            let request: KnowledgeReadRequest = parse_knowledge_body(&bytes)?;
            let limit = knowledge_read_limit(&request.read);
            let result = knowledge_read_bytes(store, &request.project_id, request.read, limit)
                .map_err(|cause| (cause, false));
            knowledge_response(limit, None, result)
        }
        "/api/knowledge/preview" => {
            let request = parse_knowledge_body(&bytes)?;
            let result = store
                .knowledge_preview(&request)
                .map_err(|cause| (cause, false))
                .and_then(|value| serde_json::to_vec(&value).map_err(|cause| (cause.into(), true)));
            knowledge_response(PREVIEW_RESPONSE_BYTES, None, result)
        }
        "/api/knowledge/command" => {
            let request: KnowledgeCommand = parse_knowledge_body(&bytes)?;
            let id = request.operation_id().to_owned();
            knowledge_response(PREVIEW_RESPONSE_BYTES, Some(&id), request.execute(store))
        }
        _ => return Err(unsupported()),
    })
}

fn require_review_objects(value: &Value) -> Result<(), Response> {
    // Serde also accepts positional arrays for structs. Reviewed input must name both fields.
    if !value
        .as_array()
        .is_some_and(|rows| rows.iter().all(Value::is_object))
    {
        return Err(error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Review each selected session again.",
        ));
    }
    Ok(())
}

fn operation(
    app: &Application,
    features: &[String],
    mut body: Value,
) -> Result<Response, Response> {
    let fields = body.as_object_mut().ok_or_else(invalid_request)?;
    let reviews = if fields.get("kind").and_then(Value::as_str) == Some("restart_resume") {
        if let Some(value) = fields.remove("reviews") {
            require_feature(features, protocol::DESKTOP_FEATURE)?;
            require_review_objects(&value)?;
            Some(typed(value)?)
        } else {
            None
        }
    } else {
        None
    };
    let mut epoch = fields.remove("expected_epoch");
    let mut candidate = fields.remove("expected_candidate_hash");
    let mut generation = fields.remove("expected_generation_id");
    let rerun = if fields.get("kind").and_then(Value::as_str) == Some("check_run") {
        let invalid_rerun = || {
            error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Review the current check result and selection again.",
            )
        };
        match (
            fields.remove("prior_run_id"),
            fields.remove("selected_revision"),
        ) {
            (None, None) => None,
            (Some(Value::String(id)), Some(revision))
                if !id.is_empty()
                    && id.len() <= 128
                    && !id.chars().any(|ch| ch.is_control() || ch.is_whitespace()) =>
            {
                Some((
                    id,
                    revision
                        .as_i64()
                        .filter(|r| *r > 0)
                        .ok_or_else(invalid_rerun)?,
                ))
            }
            _ => return Err(invalid_rerun()),
        }
    } else {
        None
    };
    let operation = typed(body)?;
    let workflow_id = match &operation {
        WebOperation::Workflow { command } => Some(command.operation_id()),
        _ => None,
    };
    operation_features(features, &operation, workflow_id)?;
    let source = match &operation {
        WebOperation::RestartResume { session_ids, .. } => match reviews {
            Some(reviews) => {
                if session_ids.is_none() {
                    return Err(invalid_request());
                }
                OperationSource::DesktopRestart { reviews }
            }
            None => OperationSource::Desktop,
        },
        WebOperation::RoleResume { .. } | WebOperation::CmuxView { .. } => match epoch.take() {
            Some(Value::String(expected_epoch)) if !expected_epoch.trim().is_empty() => {
                OperationSource::DesktopSession { expected_epoch }
            }
            _ => {
                return Err(error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "Select the exact session again.",
                ));
            }
        },
        WebOperation::Interrupt { .. }
        | WebOperation::SchedulerRunOnce
        | WebOperation::RoleDispatch { .. }
        | WebOperation::GuidanceDeliver { .. }
        | WebOperation::SwitchRoleFinish { .. }
        | WebOperation::CapabilityRecordProof { .. }
        | WebOperation::CapabilityRecordFunctionalProof { .. }
        | WebOperation::CheckRun {
            suite_name: Some(_),
            ..
        } => {
            return Err(unsupported());
        }
        WebOperation::SnapshotFreeze {
            attempt_id,
            snapshot_kind,
        } => {
            if snapshot_kind != "checkpoint" {
                return Err(unsupported());
            }
            match generation.take() {
                Some(Value::String(expected_generation_id))
                    if !attempt_id.trim().is_empty()
                        && !expected_generation_id.trim().is_empty() =>
                {
                    OperationSource::DesktopCheckpoint {
                        expected_generation_id,
                    }
                }
                _ => {
                    return Err(error(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "Select the exact implementer generation again.",
                    ));
                }
            }
        }
        WebOperation::CheckRun { check_id, .. } => match candidate.take() {
            Some(Value::String(expected_candidate_hash))
                if !expected_candidate_hash.trim().is_empty()
                    && check_id.as_ref().is_some_and(|id| !id.trim().is_empty()) =>
            {
                OperationSource::DesktopCheck {
                    expected_candidate_hash,
                    rerun,
                }
            }
            _ => {
                return Err(error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "Select the exact check and candidate again.",
                ));
            }
        },
        WebOperation::RecipeScheduleExecutionPreview { .. }
        | WebOperation::SnapshotVerify { .. }
        | WebOperation::TripSetupDispatch { .. }
        | WebOperation::RuntimeProbeLaunch { .. }
        | WebOperation::RuntimeProbeResume { .. }
        | WebOperation::SwitchRoleRequest { .. }
        | WebOperation::LegacyPreview { .. }
        | WebOperation::LegacyImport { .. }
        | WebOperation::Transcript { .. }
        | WebOperation::CmuxSetKeyboardControl { .. }
        | WebOperation::CmuxDiscardUnknown { .. }
        | WebOperation::HistoryPage { .. }
        | WebOperation::HistoryExportText { .. }
        | WebOperation::HistoryPaneOpen { .. }
        | WebOperation::HistoryPaneViews { .. }
        | WebOperation::ProviderValidationPreview { .. }
        | WebOperation::ProviderValidationStart { .. }
        | WebOperation::ProviderValidationReconcile { .. }
        | WebOperation::ProviderValidationInspect { .. }
        | WebOperation::ProviderValidationCancel { .. }
        | WebOperation::Workflow { .. } => OperationSource::Desktop,
    };
    if epoch.is_some() || candidate.is_some() || generation.is_some() {
        return Err(invalid_request());
    }
    let checked = match &operation {
        WebOperation::RestartResume { operation_id, .. }
            if matches!(&source, OperationSource::DesktopRestart { .. }) =>
        {
            Some(operation_id.as_str())
        }
        WebOperation::SwitchRoleRequest { operation_id, .. } => {
            if operation_id.trim().is_empty() {
                return Err(invalid_request());
            }
            Some(operation_id.as_str())
        }
        WebOperation::CheckRun { operation_id, .. } => Some(operation_id.as_str()),
        _ => workflow_id.or_else(|| operation.checked_operation_id()),
    }
    .map(str::to_owned);
    let result = execute_operation(app, app.service_boot_id(), operation, source);
    Ok(web_operation_response(app, checked.as_deref(), Ok(result)))
}
