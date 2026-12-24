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
    #[serde(default, deserialize_with = "non_null_grant")]
    pub grant: Option<String>,
    pub input: T,
}

fn non_null_grant<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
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
        let recipient = |value: &Recipient| {
            id(&value.attempt)
                && id(&value.session)
                && i64::try_from(value.generation).is_ok()
                && value.task_version >= 0
        };
        let key = &self.input.key;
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
    pub total: u32,
    pub needs_count: u32,
    pub offset: u32,
    pub tasks: Vec<Task>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Project {
    pub project: String,
    pub title: String,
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
}

#[derive(Deserialize, Serialize)]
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
use tokio::net::{TcpListener, TcpSocket};
use tokio::sync::{oneshot, Semaphore};
use tokio::task::{JoinHandle, JoinSet};
use tokio_rustls::TlsAcceptor;

#[derive(Clone, Serialize, PartialEq, Eq)]
pub(super) struct Interface {
    interface: String,
    address: Ipv4Addr,
    #[serde(skip)]
    mask: u32,
    #[serde(skip)]
    index: u32,
}

impl Interface {
    fn permits(&self, peer: Ipv4Addr, local: &[Ipv4Addr]) -> bool {
        let host = u32::from(peer) & !self.mask;
        peer.is_private()
            && !local.contains(&peer)
            && u32::from(peer) & self.mask == u32::from(self.address) & self.mask
            && host != 0
            && host != !self.mask
    }

    fn current(&self, peer: Option<Ipv4Addr>) -> bool {
        inventory().is_ok_and(|(interfaces, local)| {
            interfaces.contains(self) && peer.is_none_or(|ip| self.permits(ip, &local))
        })
    }
}

pub(super) fn interfaces() -> anyhow::Result<Vec<Interface>> {
    Ok(inventory()?.0)
}

fn inventory() -> anyhow::Result<(Vec<Interface>, Vec<Ipv4Addr>)> {
    use std::ffi::CStr;
    let mut interfaces = Vec::new();
    let mut local = Vec::new();
    let mut first = std::ptr::null_mut();
    // getifaddrs owns every pointer in this list until freeifaddrs. Copy only
    // AF_INET values and names, including local addresses on excluded devices.
    unsafe {
        if libc::getifaddrs(&mut first) != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut cursor = first;
        while let Some(entry) = cursor.as_ref() {
            cursor = entry.ifa_next;
            if entry.ifa_addr.is_null() || (*entry.ifa_addr).sa_family as i32 != libc::AF_INET {
                continue;
            }
            let ip = |ptr: *const libc::sockaddr| {
                Ipv4Addr::from(
                    (*ptr.cast::<libc::sockaddr_in>())
                        .sin_addr
                        .s_addr
                        .to_ne_bytes(),
                )
            };
            let address = ip(entry.ifa_addr);
            local.push(address);
            let flags = entry.ifa_flags as i32;
            let required = libc::IFF_UP | libc::IFF_RUNNING | libc::IFF_BROADCAST;
            if !address.is_private()
                || flags & required != required
                || flags & (libc::IFF_LOOPBACK | libc::IFF_POINTOPOINT) != 0
                || entry.ifa_netmask.is_null()
                || entry.ifa_name.is_null()
            {
                continue;
            }
            let name = CStr::from_ptr(entry.ifa_name).to_string_lossy();
            let index = libc::if_nametoindex(entry.ifa_name);
            let mask = u32::from(ip(entry.ifa_netmask));
            let prefix = mask.leading_ones();
            if index != 0
                && name
                    .strip_prefix("en")
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                && (8..=30).contains(&prefix)
                && mask.count_ones() == prefix
            {
                interfaces.push(Interface {
                    interface: name.into_owned(),
                    address,
                    mask,
                    index,
                });
            }
        }
        libc::freeifaddrs(first);
    }
    Ok((interfaces, local))
}

#[derive(Clone)]
pub(crate) struct Peer {
    interface: Interface,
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
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Listener {
    pub(super) fn stop(self) -> anyhow::Result<()> {
        let _ = self.stop.send(());
        tokio::runtime::Handle::try_current()?.block_on(self.task)?;
        Ok(())
    }
}

fn bind(interface: &Interface, port: u16) -> anyhow::Result<TcpListener> {
    let socket = TcpSocket::new_v4()?;
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        // Bind ingress to the selected link, even on multihomed Macs.
        let result = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::IPPROTO_IP,
                libc::IP_BOUND_IF,
                std::ptr::from_ref(&interface.index).cast(),
                std::mem::size_of::<u32>() as libc::socklen_t,
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    ensure!(cfg!(target_os = "macos"), Failure::Unsupported);
    socket.bind(SocketAddr::from((interface.address, port)))?;
    Ok(socket.listen(8)?)
}

pub(super) fn listen(app: &Application, config: &Config) -> anyhow::Result<(Listener, String)> {
    let runtime = tokio::runtime::Handle::try_current()?;
    let interface = interfaces()?
        .into_iter()
        .find(|i| i.address == config.address && i.interface == config.interface)
        .context(Failure::Blocked)?;
    let listener = bind(&interface, config.port)?;
    let mut params = rcgen::CertificateParams::new(vec![config.address.to_string()])?;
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
        listener,
        interface,
        TlsAcceptor::from(Arc::new(tls)),
        expires,
        stopped,
    ));
    Ok((Listener { stop, task }, fingerprint))
}

const CONNECTIONS: usize = 8;
const WORKERS: u32 = 3;

async fn serve(
    app: Application,
    listener: TcpListener,
    interface: Interface,
    tls: TlsAcceptor,
    expires: chrono::NaiveDate,
    mut stopped: oneshot::Receiver<()>,
) {
    let mut tasks = JoinSet::new();
    let workers = Arc::new(Semaphore::new(WORKERS as usize));
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    let failed = loop {
        tokio::select! {
            biased;
            _ = &mut stopped => break false,
            _ = tick.tick() => {
                let link = interface.clone();
                if app.is_draining() || Utc::now().date_naive() >= expires
                    || !tokio::task::spawn_blocking(move || link.current(None)).await.unwrap_or(false) {
                    break true;
                }
            }
            _ = tasks.join_next(), if !tasks.is_empty() => (),
            accepted = listener.accept(), if tasks.len() < CONNECTIONS => {
                let Ok((stream, remote)) = accepted else { break true };
                let SocketAddr::V4(remote) = remote else { continue };
                let peer = Peer { interface:interface.clone(), address:*remote.ip(), expires,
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
    drop(listener);
    if failed {
        let runtime = app.mobile.clone();
        let _ = tokio::task::spawn_blocking(move || runtime.failed()).await;
    }
    tasks.shutdown().await;
    // Timed out HTTP requests may still own a blocking SQLite job.
    let _drained = workers.acquire_many(WORKERS).await;
}

async fn http(
    app: Application,
    peer: Peer,
    workers: Arc<Semaphore>,
    request: hyper::Request<hyper::body::Incoming>,
) -> Response {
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
        let permit = workers.try_acquire_owned().map_err(|_| Failure::Busy)?;
        let global = app
            .blocking_operations
            .clone()
            .try_acquire_owned()
            .map_err(|_| Failure::Busy)?;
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
    response(host, grant, result.map_err(failure))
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
    let authority = format!("{}:{}", config.address, config.port);
    let host = headers[header::HOST]
        .to_str()
        .map_err(|_| Failure::Invalid)?;
    ensure!(
        host == authority || (config.port == 443 && host == config.address.to_string()),
        Failure::Invalid
    );
    if route == "pair" {
        let request = decode::<Pair>(app, bytes)?;
        ensure!(
            request.grant.is_none() && !headers.contains_key(header::AUTHORIZATION),
            Failure::Invalid
        );
        return access
            .enabled()?
            .pair(&request.input.offer, request.input.device);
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
    use serde_json::{json, Value};

    fn examples() -> Value {
        serde_json::from_str(include_str!("../../contracts/mobile/v1/examples.json")).unwrap()
    }

    #[test]
    fn peer_must_be_a_distinct_host_on_the_selected_link() {
        let link = Interface {
            interface: "en0".into(),
            address: Ipv4Addr::new(192, 168, 1, 10),
            mask: 0xffffff00,
            index: 1,
        };
        let local = [link.address, Ipv4Addr::new(192, 168, 1, 12)];
        assert!(link.permits(Ipv4Addr::new(192, 168, 1, 11), &local));
        for peer in [
            local[0],
            local[1],
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::new(192, 168, 2, 11),
            Ipv4Addr::new(192, 168, 1, 255),
            Ipv4Addr::new(192, 168, 1, 0),
        ] {
            assert!(!link.permits(peer, &local));
        }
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
        assert_eq!(page.tasks.len(), 1);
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
        sample["input"]["key"]["kind"] = json!("guide");
        let mismatch: Request<Action> = serde_json::from_value(sample.clone()).unwrap();
        assert!(!mismatch.valid_shape());
        sample["input"]["key"]["kind"] = json!("reply");
        sample["input"]["change"]["command"] = json!("unexpected");
        assert!(serde_json::from_value::<Request<Action>>(sample).is_err());
    }
}
