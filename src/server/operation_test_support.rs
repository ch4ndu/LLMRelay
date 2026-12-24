// Keep legacy request fixtures for service operation and admission tests.
// These helpers never open a listener and are excluded from shipped binaries.
use super::*;
use crate::protocol::ClientKind;
use axum::body::Body;
use axum::extract::{Path as AxumPath, Request, State};
use axum::http::{header, HeaderMap, HeaderName};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::sync::Mutex;
use subtle::{Choice, ConstantTimeEq};
use tokio::sync::Semaphore;

const SESSION_HEADER: &str = "x-agentpane-session";
const SESSION_COOKIE_ID_HEADER: &str = "x-agentpane-session-cookie-id";
const MAX_SESSION_COOKIE_VALUE_BYTES: usize = 256;
#[derive(Clone)]
struct WebState {
    app: Application,
    instance_id: String,
    boot_id: String,
    allowed_hosts: Vec<String>,
    session_cookie: String,
    session_cookie_id_name: String,
    browser_sessions: Arc<Mutex<VecDeque<BrowserSession>>>,
}

struct BrowserSession {
    cookie_hash: [u8; 32],
    api_token_hash: [u8; 32],
}

impl BrowserSession {
    fn new(cookie: &str, api_token: &str) -> Self {
        Self {
            cookie_hash: Sha256::digest(cookie.as_bytes()).into(),
            api_token_hash: Sha256::digest(api_token.as_bytes()).into(),
        }
    }

    fn matches(&self, presented: &Self) -> Choice {
        self.cookie_hash.ct_eq(&presented.cookie_hash)
            & self.api_token_hash.ct_eq(&presented.api_token_hash)
    }
}

/// Browsers scope cookies by host but not port, so both names use the data directory's prefix.
fn browser_session_cookie_names(data_dir: &std::path::Path) -> (String, String) {
    let digest = hex::encode(Sha256::digest(data_dir.as_os_str().as_encoded_bytes()));
    let prefix = &digest[..20];
    (
        format!("agentpane_session_{prefix}"),
        format!("agentpane_sid_{prefix}"),
    )
}

fn declared_features(headers: &HeaderMap) -> Vec<String> {
    headers
        .get(protocol::HTTP_HEADER)
        .and_then(|value| protocol::parse_declaration(value.as_bytes(), ClientKind::Browser).ok())
        .map(|declaration| declaration.required_features)
        .unwrap_or_default()
}

async fn blocking_snapshot(state: &WebState) -> Result<StateSnapshot> {
    let store = state.app.store.clone();
    let projection = tokio::task::spawn_blocking(move || crate::workflow::state(&store))
        .await
        .context("state snapshot task failed")??;
    Ok(StateSnapshot {
        incarnation: state.instance_id.clone(),
        state: projection,
    })
}

#[derive(Debug)]
enum BlockingWorkError {
    Admission,
    Interrupted(tokio::task::JoinError),
}

impl std::fmt::Display for BlockingWorkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Admission => formatter.write_str("blocking operation admission unavailable"),
            Self::Interrupted(error) => {
                write!(formatter, "blocking operation interrupted: {error}")
            }
        }
    }
}

// The closure owns admission until the blocking work ends, even if its HTTP
// caller disconnects or is cancelled while awaiting the result.
async fn admitted_blocking_work<T: Send + 'static>(
    permits: Arc<Semaphore>,
    work: impl FnOnce() -> T + Send + 'static,
) -> std::result::Result<T, BlockingWorkError> {
    let permit = permits
        .acquire_owned()
        .await
        .map_err(|_| BlockingWorkError::Admission)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(BlockingWorkError::Interrupted)
}

async fn api_role_preparations(
    State(state): State<WebState>,
    AxumPath(task_id): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = require_browser(&state, &headers) {
        return response;
    }
    let permits = Arc::clone(&state.app.blocking_operations);
    match admitted_blocking_work(permits, move || read_role_preparations(&state.app, &task_id)).await
    {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(error)) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error":format!("{error:#}")})),
        )
            .into_response(),
        Err(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error":format!("role preparation could not finish: {error:#}")})),
        )
            .into_response(),
    }
}

async fn api_command(
    State(state): State<WebState>,
    headers: HeaderMap,
    Json(command): Json<HumanCommand>,
) -> Response {
    api_command_with_executor(state, headers, command, execute_command).await
}

async fn api_command_with_executor(
    state: WebState,
    headers: HeaderMap,
    command: HumanCommand,
    execute: impl FnOnce(&Application, &HumanCommand) -> Response + Send + 'static,
) -> Response {
    if let Err(response) = require_browser(&state, &headers) {
        return response;
    }
    let task_knowledge_command = match command_features(&declared_features(&headers), &command) {
        Ok(knowledge) => knowledge,
        Err(response) => return response,
    };
    let permits = Arc::clone(&state.app.blocking_operations);
    let operation_id = command.operation_id().to_owned();
    match admitted_blocking_work(permits, move || execute(&state.app, &command)).await {
        Ok(response) => response,
        Err(error) => {
            let outcome_unknown = matches!(error, BlockingWorkError::Interrupted(_));
            if task_knowledge_command {
                return knowledge_mutation_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    &operation_id,
                    outcome_unknown,
                );
            }
            let message = if outcome_unknown {
                "The request outcome is unknown. Refresh and check before retrying."
            } else {
                "The request was not started because the service cannot accept more work."
            };
            (StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error":format!("{message} {error}"),"operation_id":operation_id,"outcome_unknown":outcome_unknown})),
            ).into_response()
        }
    }
}

async fn api_diagnostics(State(state): State<WebState>, headers: HeaderMap) -> Response {
    if let Err(response) = require_browser(&state, &headers) {
        return response;
    }
    let permits = Arc::clone(&state.app.blocking_operations);
    match admitted_blocking_work(permits, move || read_diagnostics(&state.app)).await {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error":format!("{error:#}")})),
        )
            .into_response(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error":"Diagnostics could not be read. Try again."})),
        )
            .into_response(),
    }
}

fn require_knowledge(state: &WebState, headers: &HeaderMap) -> Result<(), Response> {
    require_browser(state, headers)?;
    require_knowledge_feature(&declared_features(headers))
}

async fn knowledge_body<T: serde::de::DeserializeOwned>(
    state: &WebState,
    request: Request,
) -> Result<T, Response> {
    if let Err(response) = require_knowledge(state, request.headers()) {
        return Err(response);
    }
    let body = axum::body::to_bytes(request.into_body(), crate::knowledge::PREVIEW_REQUEST_BYTES).await
        .map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, Json(serde_json::json!({
            "error":"Shorten the input or select fewer entries; knowledge requests allow at most 32 KiB."
        }))).into_response())?;
    parse_knowledge_body(&body)
}

async fn knowledge_work<T: Serialize>(
    state: WebState,
    limit: usize,
    operation_id: Option<String>,
    work: impl FnOnce(&Store) -> Result<T> + Send + 'static,
) -> Response {
    knowledge_response_work(state, limit, operation_id, move |store| {
        let value = work(store).map_err(|error| (error, false))?;
        serde_json::to_vec(&value).map_err(|error| (error.into(), true))
    })
    .await
}

async fn knowledge_response_work(
    state: WebState,
    limit: usize,
    operation_id: Option<String>,
    work: impl FnOnce(&Store) -> KnowledgeBytes + Send + 'static,
) -> Response {
    let permits = Arc::clone(&state.app.blocking_operations);
    let result = admitted_blocking_work(permits, move || work(&state.app.store)).await;
    match (result,operation_id.as_deref()) {
        (Ok(result), id) => knowledge_response(limit, id, result),
        (Err(BlockingWorkError::Admission), Some(id)) => {
            knowledge_mutation_error(StatusCode::SERVICE_UNAVAILABLE, id, false)
        }
        (Err(BlockingWorkError::Interrupted(_)), Some(id)) => {
            knowledge_mutation_error(StatusCode::INTERNAL_SERVER_ERROR, id, true)
        }
        (Err(BlockingWorkError::Admission), None) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "Refresh and try again when the service is available",
        ).into_response(),
        (Err(BlockingWorkError::Interrupted(_)), None) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error":"The knowledge read was interrupted. Refresh and try again."})),
        ).into_response(),
    }
}

async fn api_knowledge_preview(State(state): State<WebState>, request: Request) -> Response {
    let request =
        match knowledge_body::<crate::domain::KnowledgePreviewRequest>(&state, request).await {
            Ok(request) => request,
            Err(response) => return response,
        };
    knowledge_work(
        state,
        crate::knowledge::PREVIEW_RESPONSE_BYTES,
        None,
        move |store| Ok(serde_json::to_value(store.knowledge_preview(&request)?)?),
    )
    .await
}

async fn api_knowledge_read(State(state): State<WebState>, request: Request) -> Response {
    let request = match knowledge_body::<KnowledgeReadRequest>(&state, request).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    let limit = knowledge_read_limit(&request.read);
    knowledge_response_work(state, limit, None, move |store| {
        knowledge_read_bytes(store, &request.project_id, request.read, limit)
            .map_err(|error| (error, false))
    })
    .await
}

async fn api_knowledge_command(State(state): State<WebState>, request: Request) -> Response {
    let request = match knowledge_body::<KnowledgeCommand>(&state, request).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    knowledge_response_work(
        state,
        crate::knowledge::PREVIEW_RESPONSE_BYTES,
        Some(request.operation_id().to_owned()),
        move |store| request.execute(store),
    )
    .await
}

async fn api_operation(
    State(state): State<WebState>,
    headers: HeaderMap,
    Json(operation): Json<WebOperation>,
) -> Response {
    if let Err(response) = require_browser(&state, &headers) {
        return response;
    }
    if let Err(response) = operation_features(&declared_features(&headers), &operation, None) {
        return response;
    }
    let checked_operation_id = operation.checked_operation_id().map(str::to_owned);
    let permit = match Arc::clone(&state.app.blocking_operations)
        .acquire_owned()
        .await
    {
        Ok(permit) => permit,
        Err(_) => {
            if let Some(id) = checked_operation_id.as_deref() {
                return checked_operation_error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    id,
                    false,
                    false,
                    "The request was not started. Try again after refreshing.",
                );
            }
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error":"blocking operation admission is unavailable"})),
            )
                .into_response();
        }
    };
    let app = state.app.clone();
    let worker_id = checked_operation_id.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let result = execute_operation(&app, &state.boot_id, operation, OperationSource::Browser);
        web_operation_response(&app, worker_id.as_deref(), Ok(result))
    })
    .await;
    result.unwrap_or_else(|error| {
        web_operation_response(&state.app, checked_operation_id.as_deref(), Err(error))
    })
}

fn require_browser(state: &WebState, headers: &HeaderMap) -> std::result::Result<(), Response> {
    check_origin(state, headers, true)?;
    if !has_browser_session(state, headers) {
        let mut response = (StatusCode::UNAUTHORIZED, "browser session required").into_response();
        response.headers_mut().insert(
            SESSION_COOKIE_ID_HEADER,
            state
                .session_cookie_id_name
                .parse()
                .expect("generated session cookie name"),
        );
        return Err(response);
    }
    let raw = headers.get(protocol::HTTP_HEADER).map_or(&[][..], HeaderValue::as_bytes);
    if let Err(error) = protocol::parse_declaration(raw, ClientKind::Browser) {
        let body = serde_json::json!({"error":error.guidance, "protocol_error":error});
        return Err((StatusCode::CONFLICT, Json(body)).into_response());
    }
    Ok(())
}

fn single_header(headers: &HeaderMap, name: HeaderName) -> std::result::Result<Option<&str>, ()> {
    let all = headers.get_all(name);
    let mut values = all.iter();
    match (values.next(), values.next()) {
        (None, _) => Ok(None),
        (Some(value), None) => value.to_str().map(Some).map_err(|_| ()),
        (Some(_), Some(_)) => Err(()),
    }
}

fn has_browser_session(state: &WebState, headers: &HeaderMap) -> bool {
    let (Some(cookie), Ok(Some(api_token))) = (
        instance_session_cookie(&state.session_cookie, headers),
        single_header(headers, HeaderName::from_static(SESSION_HEADER)),
    ) else {
        return false;
    };
    if api_token.len() != 64 || !api_token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return false;
    }
    let presented = BrowserSession::new(cookie, api_token);
    state.browser_sessions.lock().is_ok_and(|sessions| {
        let matched = sessions.iter().fold(Choice::from(0), |matched, session| {
            matched | session.matches(&presented)
        });
        bool::from(matched)
    })
}

/// The one value of this instance's cookie. An unreadable Cookie header or a
/// repeated or malformed instance cookie authenticates nothing, because the
/// browser's choice among them cannot be known.
fn instance_session_cookie<'a>(name: &str, headers: &'a HeaderMap) -> Option<&'a str> {
    let mut found = None;
    for header in headers.get_all(header::COOKIE) {
        for pair in header.to_str().ok()?.split(';') {
            let Some((cookie, value)) = pair.trim().split_once('=') else {
                continue;
            };
            if cookie != name {
                continue;
            }
            if found.is_some() || !is_cookie_value(value) {
                return None;
            }
            found = Some(value);
        }
    }
    found
}

/// RFC 6265 cookie-octets without quoting, within a fixed bound.
fn is_cookie_value(value: &str) -> bool {
    let cookie_octet =
        |byte: u8| matches!(byte, 0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e);
    (1..=MAX_SESSION_COOKIE_VALUE_BYTES).contains(&value.len()) && value.bytes().all(cookie_octet)
}

async fn api_permission_coverage(
    State(state): State<WebState>,
    headers: HeaderMap,
    Json(sample): Json<crate::domain::PermissionCoverageSample>,
) -> Response {
    if let Err(response) = require_browser(&state, &headers) {
        return response;
    }
    if !declared_features(&headers)
        .iter()
        .any(|f| f == protocol::TASK_INTERACTIONS_FEATURE)
    {
        return (
            StatusCode::CONFLICT,
            Json(
                serde_json::json!({"error":"Reload the dashboard to preview permission coverage."}),
            ),
        )
            .into_response();
    }
    let store = state.app.store.clone();
    match tokio::task::spawn_blocking(move || crate::permissions::coverage_preview(&store, &sample))
        .await
    {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(error)) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error":format!("{error:#}")})),
        )
            .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error":error.to_string()})),
        )
            .into_response(),
    }
}

fn check_origin(
    state: &WebState,
    headers: &HeaderMap,
    check_fetch_site: bool,
) -> std::result::Result<(), Response> {
    let invalid = |name| (StatusCode::FORBIDDEN, name).into_response();
    let host = single_header(headers, header::HOST)
        .ok()
        .flatten()
        .filter(|host| state.allowed_hosts.iter().any(|allowed| allowed == host))
        .ok_or_else(|| invalid("invalid Host header"))?;
    let origin =
        single_header(headers, header::ORIGIN).map_err(|_| invalid("invalid Origin header"))?;
    let site = single_header(headers, HeaderName::from_static("sec-fetch-site"))
        .map_err(|_| invalid("invalid Sec-Fetch-Site header"))?;
    if let Some(origin) = origin {
        if origin.strip_prefix("http://") != Some(host) {
            return Err(invalid("invalid Origin header"));
        }
    } else if check_fetch_site && !matches!(site, None | Some("same-origin" | "none")) {
        return Err(invalid("cross-site request rejected"));
    }
    Ok(())
}
