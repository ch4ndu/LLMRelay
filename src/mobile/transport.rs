use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Identity {
    pub instance: String,
    pub boot: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request<T> {
    pub version: u8,
    pub host: Identity,
    #[serde(default, deserialize_with = "non_null_string")]
    pub grant: Option<String>,
    pub input: T,
}

fn non_null_string<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
    String::deserialize(input).map(Some)
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Guide,
    Reply,
    Edit,
    Cancel,
    Decide,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Operation {
    #[serde(deserialize_with = "operation_uuid")]
    pub operation: Uuid,
    pub project: String,
    pub task: String,
    pub kind: Kind,
}

pub(super) fn operation_uuid<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Uuid, D::Error> {
    use serde::de::Error;

    let value = String::deserialize(input)?;
    let uuid = Uuid::parse_str(&value).map_err(|_| D::Error::custom("invalid operation ID"))?;
    if uuid.get_version_num() != 4
        || uuid.get_variant() != uuid::Variant::RFC4122
        || uuid.to_string() != value
    {
        return Err(D::Error::custom("expected canonical UUID v4"));
    }
    Ok(uuid)
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Recipient {
    pub attempt: String,
    pub generation: u64,
    pub session: String,
    pub task_version: i64,
    #[serde(
        default,
        deserialize_with = "non_null_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub binding: Option<String>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Tool {
    pub attempt: String,
    pub generation: u64,
    pub session: String,
    pub request: String,
    pub request_boot: String,
    pub revision: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum Decision {
    AllowOnce,
    Deny,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Change {
    Guide {
        recipient: Recipient,
        text: String,
    },
    Reply {
        recipient: Recipient,
        question: String,
        text: String,
    },
    Edit {
        recipient: Recipient,
        guidance: String,
        revision: u64,
        text: String,
    },
    Cancel {
        recipient: Recipient,
        guidance: String,
        revision: u64,
    },
    Decide {
        target: Tool,
        decision: Decision,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Action {
    pub key: Operation,
    pub change: Change,
}

impl Request<Action> {
    pub(crate) fn valid_shape(&self) -> bool {
        let id = |value: &str| {
            !value.trim().is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
        };
        let text = |value: &str| !value.trim().is_empty() && value.len() <= 8192;
        let key = &self.input.key;
        let recipient = |value: &Recipient| {
            id(&value.attempt)
                && id(&value.session)
                && i64::try_from(value.generation).is_ok()
                && value.task_version >= 0
                && value.binding.as_ref().is_none_or(|binding| {
                    key.kind == Kind::Reply
                        && binding.len() == 64
                        && binding
                            .bytes()
                            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
                })
        };
        if self.version != 1
            || !id(&self.host.instance)
            || !id(&self.host.boot)
            || !self.grant.as_deref().is_some_and(id)
            || !id(&key.project)
            || !id(&key.task)
        {
            return false;
        }
        match (&key.kind, &self.input.change) {
            (
                Kind::Guide,
                Change::Guide {
                    recipient: to,
                    text: body,
                },
            ) => recipient(to) && text(body),
            (
                Kind::Reply,
                Change::Reply {
                    recipient: to,
                    question,
                    text: body,
                },
            ) => recipient(to) && id(question) && text(body),
            (
                Kind::Edit,
                Change::Edit {
                    recipient: to,
                    guidance,
                    revision,
                    text: body,
                },
            ) => recipient(to) && id(guidance) && i64::try_from(*revision).is_ok() && text(body),
            (
                Kind::Cancel,
                Change::Cancel {
                    recipient: to,
                    guidance,
                    revision,
                },
            ) => recipient(to) && id(guidance) && i64::try_from(*revision).is_ok(),
            (Kind::Decide, Change::Decide { target, .. }) => {
                id(&target.attempt)
                    && id(&target.session)
                    && id(&target.request)
                    && id(&target.request_boot)
                    && i64::try_from(target.generation).is_ok()
                    && i64::try_from(target.revision).is_ok()
            }
            _ => false,
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Reply<T> {
    pub version: u8,
    pub host: Identity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Failure>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum Failure {
    Expired,
    Unauthorized,
    Unsupported,
    Replaced,
    Revoked,
    Pending,
    Invalid,
    Blocked,
    Busy,
    Conflict,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Page {
    pub features: Vec<String>,
    pub projects: Vec<Project>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_view_version: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scoped_total: Option<u32>,
    pub total: u32,
    pub needs_count: u32,
    pub offset: u32,
    pub tasks: Vec<Task>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Project {
    pub project: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Task {
    pub project: String,
    pub task: String,
    pub title: String,
    pub phase: String,
    pub updated_at: i64,
    pub slots: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait: Option<Wait>,
    #[serde(flatten)]
    pub status: Option<TaskStatus>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TaskStatus {
    pub group: Group,
    pub priority: i64,
    pub owner: Owner,
    pub next: Next,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_reason: Option<ReviewReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access: Option<AccessState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_reason: Option<AccessReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum Group {
    Running,
    Needs,
    Waiting,
    Done,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum Owner {
    User,
    Mac,
    Manager,
    Agent,
    None,
    Unknown,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum Next {
    ReviewPermission,
    CheckQuestion,
    Reply,
    Watch,
    ReviewPlan,
    ReviewResult,
    ReviewAgain,
    OpenMac,
    Wait,
    Complete,
    Unknown,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum ReviewReason {
    ReviewerExited,
    DeliveryFailed,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum AccessState {
    Waiting,
    Active,
    Advancing,
    Paused,
    Blocked,
    Deciding,
    AcceptedLocally,
    Declined,
    Withdrawn,
    Expired,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum AccessReason {
    Withdrawn,
    Permission,
    Changed,
    Review,
    Checks,
    Hold,
    #[serde(other)]
    Unconfirmed,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum Wait {
    Question,
    Permission,
    Watch,
    Blocked,
    #[serde(other)]
    Unknown,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for Failure {}

use super::access::{failure, identity, Config};
use super::network::{self, Ingress, Link};
use crate::diagnostics::baseline::{Outcome, Stage};
use crate::operations::Application;
use anyhow::{ensure, Context};
use axum::body::{to_bytes, Body};
use axum::http::{header, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{Datelike, Utc};
use hyper::server::conn::http1;
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, Semaphore};
use tokio::task::{JoinHandle, JoinSet};
use tokio_rustls::TlsAcceptor;

#[derive(Clone)]
pub(crate) struct Peer {
    interface: Link,
    address: Ipv4Addr,
    expires: chrono::NaiveDate,
    deadline: Instant,
}

impl Peer {
    pub(crate) fn check(&self) -> anyhow::Result<()> {
        ensure!(
            Instant::now() < self.deadline
                && Utc::now().date_naive() < self.expires
                && self.interface.current(Some(self.address)),
            Failure::Blocked
        );
        Ok(())
    }
}

pub(super) struct Listener {
    pub(super) links: Arc<[Link]>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<anyhow::Result<()>>,
    runtime: tokio::runtime::Handle,
}

impl Listener {
    pub(super) fn addresses(&self) -> Vec<Ipv4Addr> {
        self.links
            .iter()
            .filter(|link| link.active())
            .map(Link::address)
            .collect()
    }

    pub(super) fn stop(self) -> anyhow::Result<()> {
        let _ = self.stop.send(());
        self.runtime.block_on(self.task)?
    }

    #[cfg(test)]
    pub(super) fn held_listener(
        links: Arc<[Link]>,
    ) -> (Self, oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (stop, stopped) = oneshot::channel();
        let (draining, observed) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        let runtime = tokio::runtime::Handle::current();
        let task = runtime.spawn(async move {
            stopped.await?;
            let _ = draining.send(());
            resume.await?;
            Err(Failure::Blocked.into())
        });
        let listener = Self {
            links,
            stop,
            task,
            runtime,
        };
        (listener, observed, release)
    }
}

pub(super) fn listen(app: &Application, config: &mut Config) -> anyhow::Result<(Listener, String)> {
    let runtime = tokio::runtime::Handle::try_current()?;
    let listeners = network::open(config)?;
    // Never put a rejected tunnel address in the certificate or pairing code.
    config.tailscale = config.tailscale.take().filter(|route| {
        listeners
            .iter()
            .any(|entry| entry.link.address() == route.address)
    });
    let links: Arc<[Link]> = listeners
        .iter()
        .map(|ingress| ingress.link.clone())
        .collect();
    let mut names = vec![config.address.to_string()];
    if let Some(tunnel) = &config.tailscale {
        names.push(tunnel.address.to_string());
    }
    let mut params = rcgen::CertificateParams::new(names)?;
    let now = Utc::now().date_naive();
    let date =
        |d: chrono::NaiveDate| rcgen::date_time_ymd(d.year(), d.month() as u8, d.day() as u8);
    let expires = now + chrono::Duration::days(30);
    params.not_before = date(now - chrono::Duration::days(1));
    params.not_after = date(expires);
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let key = rcgen::KeyPair::generate()?;
    let cert = params.self_signed(&key)?;
    let fingerprint = hex::encode(Sha256::digest(cert.der().as_ref()));
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(
        vec![cert.der().clone()],
        rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
    )?;
    let (stop, stopped) = oneshot::channel();
    let task = runtime.spawn(serve(
        app.clone(),
        listeners,
        links.clone(),
        TlsAcceptor::from(Arc::new(tls)),
        expires,
        stopped,
    ));
    Ok((
        Listener {
            links,
            stop,
            task,
            runtime,
        },
        fingerprint,
    ))
}

const CONNECTIONS: usize = 8;
const WORKERS: u32 = 3;

async fn serve(
    app: Application,
    mut listeners: Vec<Ingress>,
    links: Arc<[Link]>,
    tls: TlsAcceptor,
    expires: chrono::NaiveDate,
    mut stopped: oneshot::Receiver<()>,
) -> anyhow::Result<()> {
    let mut tasks = JoinSet::new();
    let workers = Arc::new(Semaphore::new(WORKERS as usize));
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    let failed = loop {
        if listeners.is_empty() {
            break true;
        }
        tokio::select! {
            biased;
            _ = &mut stopped => break false,
            _ = tick.tick() => {
                if app.is_draining() || Utc::now().date_naive() >= expires {
                    break true;
                }
                let links: Vec<_> = listeners.iter().map(|entry| entry.link.clone()).collect();
                let Ok(valid) = tokio::task::spawn_blocking(move || {
                    links.into_iter().map(|link| link.current(None)).collect::<Vec<_>>()
                }).await else { break true };
                for (index, current) in valid.into_iter().enumerate().rev() {
                    if !current { listeners.remove(index); }
                }
            }
            _ = tasks.join_next(), if !tasks.is_empty() => (),
            (index, accepted) = network::accept(&listeners), if tasks.len() < CONNECTIONS => {
                let Ok((stream, remote)) = accepted else {
                    listeners.remove(index);
                    continue;
                };
                let interface = listeners[index].link.clone();
                listeners.rotate_left(1);
                let SocketAddr::V4(remote) = remote else { continue };
                let peer = Peer { interface, address:*remote.ip(), expires,
                    deadline:Instant::now() + Duration::from_secs(10) };
                let app = app.clone();
                let tls = tls.clone();
                let workers = workers.clone();
                tasks.spawn(async move {
                    let _ = tokio::time::timeout(Duration::from_secs(12), async move {
                        let check = peer.clone();
                        if !matches!(tokio::task::spawn_blocking(move || check.check()).await, Ok(Ok(()))) {
                            return;
                        }
                        let Ok(secure) = tls.accept(stream).await else { return };
                        let service = hyper::service::service_fn(move |request| {
                            let (app, peer, workers) = (app.clone(), peer.clone(), workers.clone());
                            async move {
                                Ok::<_, std::convert::Infallible>(http(app, peer, workers, request).await)
                            }
                        });
                        let _ = http1::Builder::new().keep_alive(false).max_headers(32)
                            .max_buf_size(32768).serve_connection(TokioIo::new(secure), service).await;
                    }).await;
                });
            }
        }
    };
    drop(listeners);
    let retired = if failed {
        let runtime = app.mobile.clone();
        tokio::task::spawn_blocking(move || runtime.failed(&links))
            .await
            .unwrap_or_else(|error| Err(error.into()))
    } else {
        Ok(())
    };
    tasks.shutdown().await;
    // Timed out HTTP requests may still own a blocking SQLite job.
    let _drained = workers.acquire_many(WORKERS).await;
    retired
}

async fn http(
    app: Application,
    peer: Peer,
    workers: Arc<Semaphore>,
    request: hyper::Request<hyper::body::Incoming>,
) -> Response {
    let timer = Stage::PhoneResponse.start();
    let host = identity(&app);
    let (parts, body) = request.into_parts();
    let mut grant = None;
    let result = async {
        let route = parts
            .uri
            .path()
            .strip_prefix("/mobile/v1/")
            .context(Failure::Unsupported)?
            .to_owned();
        let headers = &parts.headers;
        ensure!(
            parts.method == Method::POST
                && parts.uri.query().is_none()
                && parts.uri.authority().is_none()
                && parts.uri.scheme().is_none()
                && headers.get_all(header::HOST).iter().count() == 1
                && headers.get_all(header::AUTHORIZATION).iter().count() <= 1
                && headers.get_all(header::CONTENT_TYPE).iter().count() == 1
                && headers[header::CONTENT_TYPE].to_str().is_ok_and(|v| v
                    .split(';')
                    .next()
                    .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json")))
                && !headers.keys().any(|k| matches!(
                    k.as_str(),
                    "cookie"
                        | "via"
                        | "forwarded"
                        | "upgrade"
                        | "content-encoding"
                        | "proxy-authorization"
                ) || k.as_str().starts_with("x-forwarded-")),
            Failure::Invalid
        );
        let bytes = to_bytes(Body::new(body), 16384)
            .await
            .map_err(|_| Failure::Invalid)?;
        let admit = |stage: Stage, permits: Arc<Semaphore>| {
            let wait = stage.start();
            let permit = permits.try_acquire_owned().map_err(|_| Failure::Busy);
            wait.finish(if permit.is_ok() {
                Outcome::Ok
            } else {
                Outcome::Busy
            });
            permit
        };
        let permit = admit(Stage::PhoneLocalPermit, workers)?;
        let global = admit(Stage::PhoneGlobalPermit, app.blocking_operations.clone())?;
        let (id, result) = tokio::task::spawn_blocking(move || {
            let _permits = (permit, global);
            let mut id = None;
            let result = dispatch(&app, &peer, &route, &parts.headers, &bytes, &mut id);
            (id, result)
        })
        .await
        .context(Failure::Unknown)?;
        grant = id;
        result
    }
    .await;
    let reply = response(host, grant, result.map_err(failure));
    timer.reply(reply.status().is_success());
    reply
}

pub(super) const MAX_REPLY_BYTES: usize = 256 * 1024;

pub(super) fn guidance_budget(
    app: &Application,
    grant: &str,
    detail: &Value,
) -> anyhow::Result<usize> {
    // The empty guidance array already accounts for both brackets.
    let envelope = Reply {
        version: 1,
        host: identity(app),
        grant: Some(grant.to_owned()),
        data: Some(detail),
        error: None,
    };
    MAX_REPLY_BYTES
        .checked_sub(serde_json::to_vec(&envelope)?.len())
        .context(Failure::Unknown)
}

fn response(host: Identity, grant: Option<String>, result: Result<Value, Failure>) -> Response {
    let (data, error) = match result {
        Ok(data) => (Some(data), None),
        Err(error) => (None, Some(error)),
    };
    let status = match error {
        None => StatusCode::OK,
        Some(Failure::Unauthorized | Failure::Revoked) => StatusCode::UNAUTHORIZED,
        Some(Failure::Busy | Failure::Unknown) => StatusCode::SERVICE_UNAVAILABLE,
        Some(Failure::Invalid | Failure::Unsupported) => StatusCode::BAD_REQUEST,
        Some(_) => StatusCode::CONFLICT,
    };
    let reply = Reply {
        version: 1,
        host,
        grant,
        data,
        error,
    };
    let mut bytes = serde_json::to_vec(&reply).unwrap_or_default();
    let mut code = status;
    if bytes.len() > MAX_REPLY_BYTES || bytes.is_empty() {
        code = StatusCode::SERVICE_UNAVAILABLE;
        bytes = serde_json::to_vec(&Reply::<Value> {
            data: None,
            error: Some(Failure::Unknown),
            ..reply
        })
        .unwrap_or_default();
    }
    (
        code,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        bytes,
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    offer: String,
    device: String,
    #[serde(default, deserialize_with = "network::non_null_tunnel")]
    tailscale: Option<network::Tunnel>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    exchange: String,
}

fn decode<T: DeserializeOwned>(app: &Application, bytes: &[u8]) -> anyhow::Result<Request<T>> {
    let request: Request<T> = serde_json::from_slice(bytes).map_err(|_| Failure::Invalid)?;
    ensure!(request.version == 1, Failure::Unsupported);
    ensure!(request.host == identity(app), Failure::Unauthorized);
    Ok(request)
}

fn dispatch(
    app: &Application,
    peer: &Peer,
    route: &str,
    headers: &axum::http::HeaderMap,
    bytes: &[u8],
    grant: &mut Option<String>,
) -> anyhow::Result<Value> {
    peer.check()?;
    ensure!(!app.is_draining(), Failure::Blocked);
    let mut access = app.mobile.access.lock().map_err(|_| Failure::Blocked)?;
    let config = &access.enabled()?.config;
    let local = peer.interface.address();
    let authority = format!("{}:{}", local, config.port);
    let host = headers[header::HOST]
        .to_str()
        .map_err(|_| Failure::Invalid)?;
    ensure!(
        host == authority || (config.port == 443 && host == local.to_string()),
        Failure::Invalid
    );
    if route == "pair" {
        let request = decode::<Pair>(app, bytes)?;
        ensure!(
            request.grant.is_none() && !headers.contains_key(header::AUTHORIZATION),
            Failure::Invalid
        );
        return access.enabled()?.pair(
            &request.input.offer,
            request.input.device,
            request.input.tailscale,
        );
    }
    if route == "claim" {
        let request = decode::<Claim>(app, bytes)?;
        ensure!(
            request.grant.is_none() && !headers.contains_key(header::AUTHORIZATION),
            Failure::Invalid
        );
        return access.enabled()?.claim(&request.input.exchange);
    }
    let mut auth = |id: Option<String>| -> anyhow::Result<super::access::Scope> {
        let id = id.context(Failure::Unauthorized)?;
        let secret = headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .context(Failure::Unauthorized)?;
        let result = access.authenticate(&id, secret);
        if result.is_ok()
            || matches!(
                result
                    .as_ref()
                    .err()
                    .and_then(|e| e.downcast_ref::<Failure>()),
                Some(Failure::Revoked)
            )
        {
            *grant = Some(id);
        }
        result
    };
    let (scope, input) = match route {
        "queue" => {
            let request = decode(app, bytes)?;
            (auth(request.grant)?, Input::Queue(request.input))
        }
        "task" => {
            let request = decode(app, bytes)?;
            (auth(request.grant)?, Input::Task(request.input))
        }
        "action" => {
            let request = decode::<Action>(app, bytes)?;
            ensure!(request.valid_shape(), Failure::Invalid);
            (auth(request.grant)?, Input::Action(request.input))
        }
        "companion" => {
            let request = decode(app, bytes)?;
            (auth(request.grant)?, Input::Companion(request.input))
        }
        "status" => {
            let request = decode(app, bytes)?;
            (auth(request.grant)?, Input::Status(request.input))
        }
        _ => return Err(Failure::Unsupported.into()),
    };
    drop(access);
    let applied = matches!(
        &input,
        Input::Action(_) | Input::Companion(super::companion::Input::Write { .. })
    );
    let value = match input {
        Input::Queue(query) => super::summary::queue(app, &scope, query)?,
        Input::Task(query) => super::summary::detail(app, &scope, query)?,
        Input::Action(action) => app.mobile_action(&scope, &action, peer)?,
        Input::Status(key) => super::actions::status(app, &scope, &key)?,
        Input::Companion(input) => {
            super::companion::dispatch(app, &scope, &|| peer.check(), input)?
        }
    };
    finish_response(value, applied, || {
        peer.check()?;
        ensure!(!app.is_draining(), Failure::Blocked);
        let _current = scope.authorize()?;
        Ok(())
    })
}

pub(super) fn finish_response(
    value: Value,
    applied: bool,
    fence: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<Value> {
    // A failed final check cannot prove that the transaction rolled back.
    match fence() {
        Ok(()) => Ok(value),
        Err(_) if applied => Err(Failure::Unknown.into()),
        Err(error) => Err(error),
    }
}

enum Input {
    Queue(super::summary::Queue),
    Task(super::summary::Detail),
    Action(Action),
    Status(Operation),
    Companion(super::companion::Input),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mobile::tests::{effective, live, scope};
    use crate::server::web_operation_tests::server_test_application;
    use serde_json::{json, Value};

    fn examples() -> Value {
        serde_json::from_str(include_str!("../../contracts/mobile/v1/examples.json")).unwrap()
    }

    #[test]
    fn chat_rejects_null_before_reserving_a_first_turn() -> anyhow::Result<()> {
        use crate::mobile::{access::Feature, companion, companion_tests::intent};

        let (root, app, ..) = server_test_application();
        let mut device = scope();
        device.config.features.push(Feature::Chat);
        let first = intent(&device, Feature::Chat, companion::Target::Project {})?;
        let mut wire = json!({
            "version": 1, "host": identity(&app), "grant": device.grant,
            "input": {
                "mode": "write", "key": first.key, "projectVersion": 1, "version": 1,
                "body": {"feature": "chat", "payload": {
                    "kind": "send", "epoch": Uuid::nil(), "revision": 0, "mode": "new",
                    "message": "one", "consent": true, "profile": "print-v1/claude-opus-5-6/high"
                }}
            }
        });
        let parse = |wire: &Value| decode::<companion::Input>(&app, &serde_json::to_vec(wire)?);
        assert_eq!(json!(parse(&wire)?.input), wire["input"]);
        wire["input"]["body"]["payload"]["acknowledge"] = Value::Null;
        assert!(matches!(
            parse(&wire).map_err(failure),
            Err(Failure::Invalid)
        ));
        assert!(first.existing(&app, &device)?.is_none());
        assert_eq!(app.mobile.jobs.count()?, 0);

        wire["input"]["key"]["operation"] = json!(Uuid::new_v4());
        wire["input"]["body"]["payload"]["acknowledge"] = json!(first.key.operation);
        assert_eq!(json!(parse(&wire)?.input), wire["input"]);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn guide_rejects_null_before_queueing_for_an_unbound_manager() -> anyhow::Result<()> {
        let (root, app, manager, _) =
            crate::server::web_operation_tests::server_test_application_with_ready_worktree();
        effective(&app, &manager)?;
        let device = scope();
        let mut wire = json!({
            "version": 1, "host": identity(&app), "grant": device.grant,
            "input": {
                "key": {
                    "operation": Uuid::new_v4(), "project": "project", "task": "task", "kind": "guide"
                },
                "change": {"kind": "guide", "text": "Review the tests", "recipient": {
                    "attempt": "attempt", "generation": 1,
                    "session": manager.session_id, "taskVersion": 1
                }}
            }
        });
        let parse = |wire: &Value| decode::<Action>(&app, &serde_json::to_vec(wire)?);
        let guide = parse(&wire)?;
        assert!(guide.valid_shape());
        assert_eq!(json!(guide.input), wire["input"]);
        let counts = || -> anyhow::Result<(i64, i64)> {
            Ok(app.store.lock()?.query_row(
                "SELECT (SELECT COUNT(*) FROM operation_receipts WHERE operation_id=?1),
                        (SELECT COUNT(*) FROM guidance_messages WHERE attempt_id='attempt')",
                [guide.input.key.operation.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        };
        wire["input"]["change"]["recipient"]["binding"] = Value::Null;
        assert!(matches!(
            parse(&wire).map_err(failure),
            Err(Failure::Invalid)
        ));
        assert_eq!(counts()?, (0, 0));
        let queued = app.apply_mobile(&device, &guide.input, &|| live(&manager))?;
        assert_eq!(queued["state"], "QUEUED");
        assert_eq!(counts()?, (1, 1));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn pair_example_echoes_the_tunnel_and_rejects_null() {
        let samples = examples();
        let pairing: Request<Pair> = serde_json::from_value(samples["routePair"].clone()).unwrap();
        let tunnel: network::Tunnel =
            serde_json::from_value(samples["routeOffer"]["tailscale"].clone()).unwrap();
        assert!(pairing.input.tailscale.as_ref() == Some(&tunnel));
        let mut invalid = samples["routePair"].clone();
        invalid["input"]["tailscale"] = Value::Null;
        assert!(serde_json::from_value::<Request<Pair>>(invalid).is_err());
    }

    #[test]
    fn shared_page_and_failure_examples_keep_scope_and_unknown_states() {
        let samples = examples();
        let reply: Reply<Page> = serde_json::from_value(samples["success"].clone()).unwrap();
        assert_eq!(reply.version, 1);
        assert_eq!(reply.host.boot, "boot-1");
        assert_eq!(reply.grant.as_deref(), Some("phone"));
        assert!(reply.error.is_none());
        let page = reply.data.unwrap();
        assert!(page.queue_view_version.is_none() && page.scoped_total.is_none());
        assert_eq!(page.tasks.len(), 1);
        assert!(page.tasks[0].status.is_none());
        assert_eq!(page.projects[0].project, page.tasks[0].project);
        assert!(matches!(page.tasks[0].wait, Some(Wait::Unknown)));
        for (name, error) in [
            ("expired", Failure::Expired),
            ("unauthorized", Failure::Unauthorized),
            ("unsupported", Failure::Unsupported),
            ("replaced", Failure::Replaced),
            ("unknown", Failure::Unknown),
        ] {
            let reply: Reply<Page> = serde_json::from_value(samples[name].clone()).unwrap();
            assert!(reply.data.is_none());
            assert_eq!(reply.error, Some(error));
        }
    }

    #[test]
    fn queue_extensions_require_exact_non_null_types() {
        use crate::mobile::summary::Queue;

        let mut input = json!({"offset":0,"limit":1,"needsOnly":false});
        let legacy: Queue = serde_json::from_value(input.clone()).unwrap();
        assert!(legacy.queue_view_version.is_none());
        input["queueViewVersion"] = json!(1);
        input["group"] = json!("NEEDS");
        input["priority"] = json!(i64::MIN);
        let current: Queue = serde_json::from_value(input.clone()).unwrap();
        assert!(current.group == Some(Group::Needs));
        assert_eq!(current.priority, Some(i64::MIN));
        for (field, value) in [
            ("queueViewVersion", Value::Null),
            ("queueViewVersion", json!(1.0)),
            ("group", Value::Null),
            ("group", json!("BLOCKED")),
            ("group", json!({"NEEDS":null})),
            ("priority", Value::Null),
            ("priority", json!(u64::MAX)),
        ] {
            let mut invalid = input.clone();
            invalid[field] = value;
            assert!(serde_json::from_value::<Queue>(invalid).is_err());
        }
    }

    #[test]
    fn guidance_requires_the_reviewed_task_version() {
        let samples = examples();
        let mut sample = samples["action"].clone();
        let recipient = &mut sample["input"]["change"]["recipient"];
        assert_eq!(*recipient, samples["detail"]["data"]["manager"]);
        let reviewed: Recipient = serde_json::from_value(recipient.clone()).unwrap();
        assert_eq!(reviewed.task_version, 7);
        recipient["taskVersion"] = json!(-1);
        let negative: Request<Action> = serde_json::from_value(sample.clone()).unwrap();
        assert!(!negative.valid_shape());
        sample["input"]["change"]["recipient"]
            .as_object_mut()
            .unwrap()
            .remove("taskVersion");
        assert!(serde_json::from_value::<Request<Action>>(sample).is_err());
    }

    #[test]
    fn shared_allow_once_round_trips_with_its_recorded_receipt() {
        let samples = examples();
        let request: Request<Action> = serde_json::from_value(samples["decide"].clone()).unwrap();
        assert!(request.valid_shape());
        assert!(matches!(
            request.input.change,
            Change::Decide {
                decision: Decision::AllowOnce,
                ..
            }
        ));
        assert_eq!(
            json!({"version": request.version, "host": request.host,
                   "grant": request.grant, "input": request.input}),
            samples["decide"]
        );
        let reply: Reply<Value> = serde_json::from_value(samples["recorded"].clone()).unwrap();
        assert_eq!(
            reply.data,
            Some(json!({"key": request.input.key, "state": "RECORDED"}))
        );
        assert_eq!(serde_json::to_value(reply).unwrap(), samples["recorded"]);
    }

    #[test]
    fn shared_reply_action_requires_the_exact_shape_and_kind() {
        let mut sample = examples()["action"].clone();
        let request: Request<Action> = serde_json::from_value(sample.clone()).unwrap();
        assert!(request.valid_shape());
        assert!(matches!(request.input.change, Change::Reply { question, .. } if question == "q1"));
        let mut structured = sample.clone();
        structured["input"]["change"]["recipient"]["binding"] = json!("a".repeat(64));
        let bound: Request<Action> =
            serde_json::from_slice(&serde_json::to_vec(&structured).unwrap()).unwrap();
        assert!(bound.valid_shape());
        assert_eq!(json!(bound.input), structured["input"]);
        sample["input"]["key"]["kind"] = json!("guide");
        let mismatch: Request<Action> = serde_json::from_value(sample.clone()).unwrap();
        assert!(!mismatch.valid_shape());
        sample["input"]["key"]["kind"] = json!("reply");
        sample["input"]["change"]["command"] = json!("unexpected");
        assert!(serde_json::from_value::<Request<Action>>(sample).is_err());
    }
}
