use super::{
    encode_control_response, read_control_message, read_until_shutdown, write_control_frame,
    ControlConnection, ControlQueueFull, ControlResponse, ControlWork, PeerAdmissionProof,
    CONTROL_WRITE_DEADLINE,
};
use crate::config::InstancePaths;
use crate::diagnostics::baseline::Stage;
use crate::domain::PeerProcessIdentity;
use crate::operations::application_reads::{
    confirm_release, decode_object, named_fields, Audience, Handoff, ReadQuery, ReadRefusal,
    ReaderGuard, Registry, Selection,
};
use crate::operations::Application;
use crate::protocol::ClientKind;
use crate::service::{ApplicationBinding, ImageFile};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::future::Future;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::watch;

pub(super) const ADMIN_PATH: &str = "/desktop/reads";
pub(crate) const MAX_READER_REQUEST_BYTES: usize = 16 * 1024;
const MAX_READER_REPLY_BYTES: usize = 128 * 1024;
const EXCHANGE_LIMIT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
enum InstalledImage {
    App,
    Helper,
}

/// A live peer proven to run one image of the app bundle that installed this service.
#[derive(Clone)]
pub(crate) struct VerifiedPeer {
    proof: PeerAdmissionProof,
    binding: Arc<ApplicationBinding>,
    image: InstalledImage,
    started: (i64, i64),
}

impl VerifiedPeer {
    pub(super) fn mac_app(app: &Application, proof: Option<&PeerAdmissionProof>) -> Result<Self> {
        Self::verify(app, proof, InstalledImage::App)
    }

    fn verify(
        app: &Application,
        proof: Option<&PeerAdmissionProof>,
        image: InstalledImage,
    ) -> Result<Self> {
        let proof = proof
            .context("Shared reads require the retained macOS audit-token proof")?
            .clone();
        let running = proof.executable_path()?;
        let binding = app.application_reads.installation(&app.paths, &running)?;
        let started = generation_start(&proof)?;
        let peer = Self {
            proof,
            binding,
            image,
            started,
        };
        peer.revalidate(&app.paths)?;
        Ok(peer)
    }

    fn file(&self) -> &ImageFile {
        match self.image {
            InstalledImage::App => &self.binding.app,
            InstalledImage::Helper => &self.binding.helper,
        }
    }

    pub(crate) fn identity(&self) -> &PeerProcessIdentity {
        &self.proof.identity
    }

    pub(crate) fn shares_installation(&self, other: &Self) -> bool {
        self.binding == other.binding
    }

    /// Reads file metadata, so call it only from blocking work.
    pub(crate) fn revalidate(&self, paths: &InstancePaths) -> Result<()> {
        self.binding.revalidate(paths)?;
        if generation_start(&self.proof)? != self.started || !self.file().predates(self.started) {
            bail!("The connected program changed after it started")
        }
        self.require_running()
    }

    fn require_running(&self) -> Result<()> {
        if self.proof.executable_path()? != self.file().path() {
            bail!("The connected program is not the expected installed program")
        }
        Ok(())
    }

    pub(crate) fn require_unmanaged(&self, app: &Application) -> Result<()> {
        if app
            .supervisor
            .peer_is_managed_for(self.identity(), Stage::DesktopPostInventory)?
        {
            bail!("Managed agents cannot receive shared reads")
        }
        self.require_running()
    }
}

fn generation_start(proof: &PeerAdmissionProof) -> Result<(i64, i64)> {
    let start = crate::supervisor::paired_generation_start(proof.identity.pid)?;
    let (seconds, micros) = start
        .split_once(':')
        .context("Kernel process start time is malformed")?;
    Ok((seconds.parse()?, micros.parse::<i64>()? * 1000))
}

/// The complete reader protocol. A reader cannot send any other control request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ReaderRequest {
    Open {
        #[serde(deserialize_with = "named_fields")]
        access: Selection,
    },
    Status {},
    Read {
        #[serde(deserialize_with = "named_fields")]
        query: ReadQuery,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReaderFailure {
    pub(crate) code: String,
    pub(crate) message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReaderReply {
    pub(crate) ok: bool,
    /// The service closes the connection after this reply.
    pub(crate) ended: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<ReaderFailure>,
}

impl ReaderReply {
    fn answered(result: Value, ended: bool) -> Self {
        Self {
            ok: true,
            ended,
            result: Some(result),
            error: None,
        }
    }

    pub(crate) fn refused(refusal: ReadRefusal, ended: bool) -> Self {
        Self {
            ok: false,
            ended,
            result: None,
            error: Some(ReaderFailure {
                code: refusal.code().to_owned(),
                message: refusal.to_string(),
            }),
        }
    }

    fn frame(&self) -> Result<Vec<u8>> {
        let mut frame = serde_json::to_vec(self)?;
        if frame.len() > MAX_READER_REPLY_BYTES {
            bail!("The shared read reply exceeds its size limit")
        }
        frame.push(b'\n');
        Ok(frame)
    }
}

struct LiveReader {
    guard: ReaderGuard<VerifiedPeer>,
    peer: Arc<VerifiedPeer>,
}

pub(super) async fn serve_reader(
    app: &Application,
    proof: Option<PeerAdmissionProof>,
    reader: &mut BufReader<OwnedReadHalf>,
    writer: &mut OwnedWriteHalf,
    stop: &mut watch::Receiver<bool>,
    release: &mut watch::Receiver<AtomicBool>,
    idle_limit: Duration,
) -> Result<()> {
    let requests = &app.application_reads.requests;
    let mut live: Option<LiveReader> = None;
    loop {
        let line = tokio::time::timeout(
            idle_limit,
            read_until_shutdown(
                reader,
                stop,
                release,
                true,
                MAX_READER_REQUEST_BYTES,
                "shared read request",
            ),
        )
        .await
        .map_err(|_| anyhow!("control connection idle read deadline expired"))??;
        let Some(line) = line else { return Ok(()) };
        let reply = match decode_object::<ReaderRequest>(&line) {
            Err(_) => ReaderReply::refused(ReadRefusal::Invalid, true),
            Ok(ReaderRequest::Open { access }) if live.is_none() => {
                match open_reader(app, proof.clone(), access).await? {
                    Ok(opened) => status_reply(requests, live.insert(opened))?,
                    Err(refusal) => ReaderReply::refused(refusal, true),
                }
            }
            Ok(request) => match (request, &live) {
                (ReaderRequest::Status {}, Some(live)) => status_reply(requests, live)?,
                (ReaderRequest::Read { query }, Some(live)) => {
                    match send_read(app, live, query, writer).await? {
                        None => continue,
                        Some(refusal) => ReaderReply::refused(refusal, refusal.ends_access()),
                    }
                }
                _ => ReaderReply::refused(ReadRefusal::Invalid, false),
            },
        };
        write_control_frame(writer, &reply.frame()?).await?;
        if reply.ended {
            return Ok(());
        }
    }
}

fn status_reply(requests: &Registry<VerifiedPeer>, live: &LiveReader) -> Result<ReaderReply> {
    Ok(match requests.status(live.guard.id()) {
        Ok(status) => {
            let ended = !status.state.is_live();
            ReaderReply::answered(serde_json::to_value(status)?, ended)
        }
        Err(refusal) => ReaderReply::refused(refusal, true),
    })
}

/// Runs admitted blocking work. The permit stays with the worker if its caller leaves.
async fn run_admitted<T: Send + 'static>(
    app: &Application,
    admission: ControlWork,
    work: impl FnOnce(&Application) -> Result<T, ReadRefusal> + Send + 'static,
) -> Result<Result<T, ReadRefusal>> {
    let permit = match admission.acquire(app).await {
        Ok(permit) => permit,
        Err(error) if error.is::<ControlQueueFull>() => return Ok(Err(ReadRefusal::Busy)),
        Err(error) => return Err(error),
    };
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work(&app)
    })
    .await
    .context("join shared read work")
}

async fn open_reader(
    app: &Application,
    proof: Option<PeerAdmissionProof>,
    access: Selection,
) -> Result<Result<LiveReader, ReadRefusal>> {
    let verified = run_admitted(app, ControlWork::Ordinary, move |app| {
        VerifiedPeer::verify(app, proof.as_ref(), InstalledImage::Helper)
            .map_err(|_| ReadRefusal::Unavailable)
    })
    .await?;
    Ok(verified.and_then(|peer| {
        let peer = Arc::new(peer);
        let guard = app
            .application_reads
            .requests
            .open(access, Arc::clone(&peer))?;
        Ok(LiveReader { guard, peer })
    }))
}

/// Sends the page itself, or returns the refusal to send in its place.
async fn send_read(
    app: &Application,
    live: &LiveReader,
    query: ReadQuery,
    writer: &mut OwnedWriteHalf,
) -> Result<Option<ReadRefusal>> {
    let prepare = || {
        let id = live.guard.id().to_owned();
        let peer = Arc::clone(&live.peer);
        let query = query.clone();
        run_admitted(app, ControlWork::Ordinary, move |app| {
            let requests = &app.application_reads.requests;
            let require_peer = || {
                peer.revalidate(&app.paths).map_err(|_| {
                    requests.end_changed(&id);
                    ReadRefusal::Changed
                })
            };
            require_peer()?;
            let (answer, handoff) = requests.read(&app.store, &id, Audience::Reader, &query)?;
            require_peer()?;
            let frame = ReaderReply::answered(answer, false)
                .frame()
                .map_err(|_| ReadRefusal::Unreadable)?;
            Ok((Arc::new(frame), handoff))
        })
    };
    release_when_ready(writer, || live.peer.require_running(), prepare).await
}

/// Waits for the socket before each source check, so no wait separates the check from its first
/// bytes. One deadline covers every attempt.
async fn release_when_ready<P, F>(
    writer: &mut OwnedWriteHalf,
    require_peer: impl Fn() -> Result<()>,
    prepare: impl Fn() -> F,
) -> Result<Option<ReadRefusal>>
where
    F: Future<Output = Result<Result<(Arc<Vec<u8>>, Handoff<P>), ReadRefusal>>>,
{
    let deadline = tokio::time::Instant::now() + CONTROL_WRITE_DEADLINE;
    let expired = |_| anyhow!("control response write deadline expired");
    loop {
        tokio::time::timeout_at(deadline, writer.writable())
            .await
            .map_err(expired)??;
        let prepared = tokio::time::timeout_at(deadline, prepare())
            .await
            .map_err(expired)??;
        let (frame, handoff) = match prepared {
            Ok(prepared) => prepared,
            Err(refusal) => return Ok(Some(refusal)),
        };
        match release_frame(writer, &frame, &handoff, &require_peer).await? {
            Released::Sent => return Ok(None),
            Released::Refused(refusal) => return Ok(Some(refusal)),
            Released::Blocked => {}
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Released {
    Sent,
    Blocked,
    Refused(ReadRefusal),
}

/// Never waits before the first accepted bytes, which release the result.
pub(super) async fn release_frame<P>(
    writer: &mut OwnedWriteHalf,
    frame: &[u8],
    handoff: &Handoff<P>,
    require_peer: impl Fn() -> Result<()>,
) -> Result<Released> {
    require_peer()?;
    let sent = match handoff.publish(|| writer.try_write(frame)) {
        Err(refusal) => return Ok(Released::Refused(refusal)),
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
            return Ok(Released::Blocked)
        }
        Ok(sent) => sent?,
    };
    if sent == 0 {
        bail!("The shared read connection closed")
    }
    write_control_frame(writer, &frame[sent..]).await?;
    Ok(Released::Sent)
}

/// Carries a shared view's decision and app proof to the desktop writer.
#[derive(Clone)]
pub(crate) struct DesktopRelease {
    handoff: Handoff<VerifiedPeer>,
    actor: Arc<VerifiedPeer>,
}

impl std::fmt::Debug for DesktopRelease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("DesktopRelease")
    }
}

impl DesktopRelease {
    pub(crate) fn new(handoff: Handoff<VerifiedPeer>, actor: VerifiedPeer) -> Self {
        Self {
            handoff,
            actor: Arc::new(actor),
        }
    }

    pub(super) async fn write(
        &self,
        app: &Application,
        writer: &mut OwnedWriteHalf,
        frame: Vec<u8>,
    ) -> Result<bool> {
        let frame = Arc::new(frame);
        let prepare = || {
            let (frame, handoff) = (Arc::clone(&frame), self.handoff.clone());
            let actor = Arc::clone(&self.actor);
            run_admitted(app, ControlWork::Required, move |app| {
                confirm_release(app, &actor, &handoff)?;
                Ok((frame, handoff))
            })
        };
        let refusal = release_when_ready(writer, || self.actor.require_running(), prepare).await?;
        let Some(refusal) = refusal else {
            return Ok(true);
        };
        let failure = ControlResponse::failure(refusal.into());
        write_control_frame(writer, &encode_control_response(&failure)?.0).await?;
        Ok(false)
    }
}

/// The client side of one reader connection. It never reconnects.
pub(crate) struct ReaderConnection(ControlConnection);

impl ReaderConnection {
    pub(crate) async fn connect(socket: &Path) -> Result<Self> {
        ControlConnection::connect_for_kind(socket, ClientKind::SharedReader)
            .await
            .map(Self)
    }

    pub(crate) async fn exchange(&mut self, request: &ReaderRequest) -> Result<ReaderReply> {
        let reply = tokio::time::timeout(EXCHANGE_LIMIT, self.exchange_frame(request))
            .await
            .context("The service did not answer the read request")
            .and_then(|reply| reply);
        if !matches!(&reply, Ok(reply) if !reply.ended) {
            self.0.reader.take();
            self.0.writer.take();
        }
        reply
    }

    async fn exchange_frame(&mut self, request: &ReaderRequest) -> Result<ReaderReply> {
        let mut frame = serde_json::to_vec(request)?;
        if frame.len() > MAX_READER_REQUEST_BYTES {
            bail!("The read request is too large")
        }
        frame.push(b'\n');
        let (reader, writer) = self
            .0
            .reader
            .as_mut()
            .zip(self.0.writer.as_mut())
            .context("The read connection is closed")?;
        writer.write_all(&frame).await?;
        let line = read_control_message(reader, MAX_READER_REPLY_BYTES, "shared read reply")
            .await?
            .context("The service closed the read connection")?;
        serde_json::from_slice(&line).context("The service returned an invalid read reply")
    }

    /// Completes when the service closes the idle connection.
    pub(crate) async fn closed(&mut self) -> Result<()> {
        let Some(reader) = self.0.reader.as_mut() else {
            return Ok(());
        };
        if !reader.fill_buf().await?.is_empty() {
            bail!("The service sent an unexpected read reply")
        }
        Ok(())
    }
}
