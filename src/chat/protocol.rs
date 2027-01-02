use super::{native, native_workspace};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{de::IgnoredAny, Deserialize, Serialize};
use serde_json::json;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Profile {
    pub model: String,
    pub effort: String,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            model: super::protection::MODEL.into(),
            effort: super::protection::EFFORT.into(),
        }
    }
}

impl Profile {
    pub(super) fn choices() -> [Self; 3] {
        [
            Self::default(),
            Self {
                effort: "medium".into(),
                ..Self::default()
            },
            Self {
                model: "claude-opus-5-5".into(),
                ..Self::default()
            },
        ]
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProjectReview {
    pub version: i64,
    pub repository_path: String,
    pub repository_identity: String,
    pub display_name: String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Command {
    Open {
        operation_id: String,
        expected_version: i64,
        title: String,
        // Older open requests predate selectable models and always used Opus 5.6 High.
        #[serde(default)]
        profile: Profile,
        #[serde(deserialize_with = "Option::deserialize")]
        project_id: Option<String>,
        #[serde(deserialize_with = "Option::deserialize")]
        project_review: Option<ProjectReview>,
        text_only: bool,
        #[serde(deserialize_with = "Option::deserialize")]
        path: Option<String>,
        allow_limited: bool,
    },
    OpenNativeClaude {
        operation_id: String,
        expected_version: i64,
        title: String,
        profile: Profile,
        location: native_workspace::Selection,
        consent: native::Consent,
    },
    OpenNativeShell {
        operation_id: String,
        expected_version: i64,
        title: String,
        location: native_workspace::Selection,
        consent: native::Consent,
    },
    ContinueNativeClaude {
        operation_id: String,
        expected_version: i64,
        title: String,
        profile: Profile,
        prior: native::Prior,
        consent: native::Consent,
    },
    Close(Target),
    Pause(Target),
    Resume(Target),
    DeleteRecording(Target),
    Limits {
        operation_id: String,
        expected_version: i64,
        open_limit: i64,
        per_chat_bytes: i64,
        total_bytes: i64,
        trim_key: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    pub operation_id: String,
    pub chat_id: String,
    pub epoch: String,
    pub expected_version: i64,
}

impl Command {
    pub(super) fn valid_scope(&self) -> bool {
        match self {
            Self::Open { profile, .. } if !Profile::choices().contains(profile) => false,
            Self::Open {
                text_only: false, ..
            }
            | Self::Open {
                allow_limited: false,
                ..
            } => false,
            Self::Open {
                project_id,
                project_review,
                path,
                ..
            } => match (project_id, project_review) {
                (None, None) => true,
                (Some(id), Some(review)) => {
                    path.is_none()
                        && !id.is_empty()
                        && review.version > 0
                        && !review.repository_identity.is_empty()
                        && !review.display_name.is_empty()
                        && std::path::Path::new(&review.repository_path).is_absolute()
                }
                _ => false,
            },
            Self::OpenNativeClaude {
                profile,
                location,
                consent,
                ..
            } => native::profiles().contains(profile) && location.valid() && consent.valid(),
            Self::OpenNativeShell {
                location, consent, ..
            } => location.valid() && consent.valid(),
            Self::ContinueNativeClaude {
                profile, consent, ..
            } => native::profiles().contains(profile) && consent.valid(),
            _ => true,
        }
    }

    // The reviewed settings version and title of any command that starts a process.
    pub(super) fn opening(&self) -> Option<(i64, &str)> {
        match self {
            Self::Open {
                expected_version,
                title,
                ..
            }
            | Self::OpenNativeClaude {
                expected_version,
                title,
                ..
            }
            | Self::OpenNativeShell {
                expected_version,
                title,
                ..
            }
            | Self::ContinueNativeClaude {
                expected_version,
                title,
                ..
            } => Some((*expected_version, title.as_str())),
            _ => None,
        }
    }

    pub(super) fn native(&self) -> bool {
        matches!(
            self,
            Self::OpenNativeClaude { .. }
                | Self::OpenNativeShell { .. }
                | Self::ContinueNativeClaude { .. }
        )
    }

    pub(super) fn id(&self) -> &str {
        match self {
            Self::Open { operation_id, .. }
            | Self::OpenNativeClaude { operation_id, .. }
            | Self::OpenNativeShell { operation_id, .. }
            | Self::ContinueNativeClaude { operation_id, .. }
            | Self::Limits { operation_id, .. } => operation_id,
            Self::Close(t) | Self::Pause(t) | Self::Resume(t) | Self::DeleteRecording(t) => {
                &t.operation_id
            }
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Limits {
    pub expected_version: i64,
    pub open_limit: i64,
    pub per_chat_bytes: i64,
    pub total_bytes: i64,
}

pub(super) const MIB: i64 = 1024 * 1024;
impl Limits {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=8).contains(&self.open_limit)
                && (MIB..=1024 * MIB).contains(&self.per_chat_bytes)
                && (self.per_chat_bytes..=8192 * MIB).contains(&self.total_bytes),
            super::Refused("Choose 1–8 chats, 1–1024 MiB per chat and up to 8192 MiB total.")
        );
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Mode {
    Live,
    Recording,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Read {
    pub chat_id: String,
    pub epoch: String,
    pub cursor: i64,
    pub mode: Mode,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Action {
    Attach,
    Message,
    Input,
    Resize,
    Detach,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Terminal {
    pub kind: Action,
    pub chat_id: String,
    pub epoch: String,
    pub binding: String,
    pub sequence: i64,
    pub expected_attachment_revision: Option<i64>,
    pub expected_output: Option<i64>,
    // Names the reviewed foreground job of a native terminal.
    pub expected_job: Option<i64>,
    pub data: Option<String>,
    pub rows: Option<u16>,
    pub columns: Option<u16>,
}

impl Terminal {
    pub(super) fn parse(body: serde_json::Value) -> Result<Self> {
        let count = body.as_object().map_or(0, |fields| fields.len());
        let action: Self =
            serde_json::from_value(body).map_err(|_| anyhow::anyhow!("Invalid chat action."))?;
        let valid = match action.kind {
            Action::Attach => {
                count == 7 + usize::from(action.expected_job.is_some())
                    && action.expected_attachment_revision.is_some()
                    && action.expected_output.is_some()
            }
            Action::Input => count == 6 && action.data.is_some(),
            Action::Message => {
                count == 7 && action.expected_output.is_some() && action.data.is_some()
            }
            Action::Resize => count == 7 && action.rows.is_some() && action.columns.is_some(),
            Action::Detach => count == 5,
        };
        ensure!(valid, "Unexpected chat action fields.");
        Ok(action)
    }
}

const READY: &str = "Ready to send.\r\n";
const MAX_LINE: usize = 2 * 1024 * 1024;
const MAX_REPLY: usize = 256 * 1024;
pub(super) const STOPPED: &str = "Claude Code could not confirm this conversation or reply. Check sign-in and usage limits in Claude Code. A sent message may have been billed. Nothing was resent.";

fn supplied_session<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

// Only these fields participate in the protocol. Unused CLI metadata is skipped.
#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    subtype: Option<String>,
    #[serde(default, deserialize_with = "supplied_session")]
    session_id: Option<String>,
    response: Option<ControlReply>,
    model: Option<String>,
    effort: Option<ReportedEffort>,
    tools: Option<Vec<IgnoredAny>>,
    mcp_servers: Option<Vec<IgnoredAny>>,
    message: Option<Assistant>,
    parent_tool_use_id: Option<IgnoredAny>,
    #[serde(default)]
    permission_denials: Vec<IgnoredAny>,
    error: Option<IgnoredAny>,
    #[serde(default)]
    errors: Vec<IgnoredAny>,
    is_error: Option<bool>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ReportedEffort {
    Name(String),
    Detail { level: String },
}

impl ReportedEffort {
    fn name(&self) -> &str {
        match self {
            Self::Name(name) | Self::Detail { level: name } => name,
        }
    }
}

#[derive(Deserialize)]
struct ControlReply {
    request_id: String,
    subtype: String,
    #[serde(default, deserialize_with = "supplied_session")]
    session_id: Option<String>,
    error: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct Assistant {
    role: String,
    content: Vec<Block>,
    #[serde(default, deserialize_with = "supplied_session")]
    session_id: Option<String>,
    model: Option<String>,
    effort: Option<ReportedEffort>,
    stop_reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Block {
    Text { text: String },
    Thinking,
    RedactedThinking,
}

#[derive(Default)]
enum Phase {
    Initializing {
        request: String,
        confirmed: bool,
        bound: bool,
    },
    Ready,
    Writing,
    Sent,
    Receiving(String),
    #[default]
    Stopped,
}

#[derive(Default)]
pub(super) struct Conversation {
    session: String,
    profile: Profile,
    phase: Phase,
    line: Vec<u8>,
    partial_since: Option<Instant>,
}

impl Conversation {
    pub(super) fn new(session: uuid::Uuid, profile: Profile) -> (Self, String) {
        let request = uuid::Uuid::new_v4().to_string();
        let initialize = json!({"type":"control_request","request_id":request,
            "request":{"subtype":"initialize"}})
        .to_string()
            + "\n";
        (
            Self {
                session: session.to_string(),
                profile,
                phase: Phase::Initializing {
                    request,
                    confirmed: false,
                    bound: false,
                },
                line: Vec::new(),
                partial_since: None,
            },
            initialize,
        )
    }

    pub(super) fn ready(&self) -> bool {
        matches!(self.phase, Phase::Ready) && self.line.is_empty()
    }

    pub(super) fn turn_pending(&self) -> bool {
        // A partial idle event blocks writes without promising a new reply cursor.
        !matches!(self.phase, Phase::Ready) || self.stopped()
    }

    pub(super) fn stopped(&self) -> bool {
        matches!(self.phase, Phase::Stopped)
            || self
                .partial_since
                .is_some_and(|at| at.elapsed() > Duration::from_secs(30))
    }

    pub(super) fn stop(&mut self) {
        self.phase = Phase::Stopped;
        self.line.clear();
    }

    pub(super) fn begin(&mut self, data: &str) -> Result<Vec<u8>> {
        ensure!(
            self.ready(),
            "Wait for Claude to finish before sending another message."
        );
        let bytes = STANDARD.decode(data).context("Invalid message encoding.")?;
        ensure!(
            bytes.len() <= 16_384 && STANDARD.encode(&bytes) == data,
            "Use at most 16 KiB of plain text."
        );
        let text = std::str::from_utf8(&bytes).context("Use UTF-8 text.")?;
        ensure!(
            !text.trim().is_empty()
                && !text.trim_start().starts_with('/')
                && !text
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\t')),
            "Enter plain text without slash commands or terminal controls."
        );
        let mut body = serde_json::to_vec(&json!({"type":"user","session_id":self.session,
            "message":{"role":"user","content":text},"parent_tool_use_id":null}))?;
        // Even a reader that accepts a final line at EOF must see incomplete JSON until commit.
        ensure!(body.pop() == Some(b'}'), STOPPED);
        self.phase = Phase::Writing;
        Ok(body)
    }

    pub(super) fn commit(&mut self, pipe: &impl std::os::fd::AsRawFd) -> Result<()> {
        ensure!(
            matches!(self.phase, Phase::Writing) && self.line.is_empty(),
            STOPPED
        );
        self.phase = Phase::Stopped;
        super::launch::write_once(pipe, b"}\n")?;
        self.phase = Phase::Sent;
        Ok(())
    }

    pub(super) fn receive(&mut self, bytes: &[u8]) -> Result<Option<String>> {
        let result = self.decode(bytes);
        if result.is_err() {
            self.stop();
        }
        result
    }

    fn decode(&mut self, bytes: &[u8]) -> Result<Option<String>> {
        ensure!(!self.stopped(), STOPPED);
        let mut display = None;
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            ensure!(self.line.len() + part.len() <= MAX_LINE, STOPPED);
            self.line.extend_from_slice(part);
            if part.last() != Some(&b'\n') {
                self.partial_since.get_or_insert_with(Instant::now);
                break;
            }
            self.partial_since = None;
            let event: Event =
                serde_json::from_slice(&self.line).map_err(|_| anyhow::anyhow!(STOPPED))?;
            self.line.clear();
            if let Some(text) = self.event(event)? {
                display = Some(text);
            }
        }
        Ok(display)
    }

    fn event(&mut self, event: Event) -> Result<Option<String>> {
        let bound = event.session_id.as_deref() == Some(self.session.as_str());
        ensure!(
            (event.session_id.is_none() || bound)
                && event
                    .model
                    .as_ref()
                    .is_none_or(|model| model == &self.profile.model)
                && event
                    .effort
                    .as_ref()
                    .is_none_or(|effort| effort.name() == self.profile.effort)
                && event.error.is_none()
                && event.errors.is_empty()
                && event.permission_denials.is_empty()
                && event.tools.as_ref().is_none_or(Vec::is_empty)
                && event.mcp_servers.as_ref().is_none_or(Vec::is_empty)
                && event.is_error != Some(true)
                && event.parent_tool_use_id.is_none(),
            STOPPED
        );
        match (
            event.kind.as_str(),
            event.subtype.as_deref(),
            &mut self.phase,
        ) {
            (
                "control_response",
                _,
                Phase::Initializing {
                    request, confirmed, ..
                },
            ) => {
                let reply = event.response.context(STOPPED)?;
                ensure!(
                    !*confirmed
                        && reply.request_id == *request
                        && reply
                            .session_id
                            .as_ref()
                            .is_none_or(|id| id == &self.session)
                        && reply.subtype == "success"
                        && reply.error.is_none(),
                    STOPPED
                );
                *confirmed = true;
            }
            ("system", Some("ui_invalidate"), phase) if bound => {
                if let Phase::Initializing { bound, .. } = phase {
                    *bound = true;
                }
            }
            ("auth_status" | "rate_limit_event", _, _) => {}
            ("system", Some("init"), Phase::Sent) if bound => {
                ensure!(
                    event.model.as_ref() == Some(&self.profile.model)
                        && event.tools.is_some()
                        && event.mcp_servers.is_some(),
                    STOPPED
                );
                self.phase = Phase::Receiving(String::new());
            }
            ("assistant", _, Phase::Receiving(reply)) if bound => {
                let message = event.message.context(STOPPED)?;
                ensure!(
                    message.role == "assistant"
                        && message
                            .session_id
                            .as_ref()
                            .is_none_or(|id| id == &self.session)
                        && message
                            .model
                            .as_deref()
                            .is_none_or(|model| model == self.profile.model)
                        && message
                            .effort
                            .as_ref()
                            .is_none_or(|effort| effort.name() == self.profile.effort)
                        && message.stop_reason.as_deref() != Some("tool_use"),
                    STOPPED
                );
                for block in message.content {
                    if let Block::Text { text } = block {
                        ensure!(reply.len() + text.len() <= MAX_REPLY, STOPPED);
                        reply.push_str(&text);
                    }
                }
            }
            ("result", Some("success"), Phase::Receiving(reply)) if bound => {
                ensure!(
                    event.is_error == Some(false) && !reply.trim().is_empty(),
                    STOPPED
                );
                let mut text = String::new();
                for line in reply.lines() {
                    if line.chars().any(|c| c.is_control() && c != '\t') {
                        text.push_str("[Line with terminal controls omitted]");
                    } else {
                        text.push_str(line);
                    }
                    text.push_str("\r\n");
                    ensure!(text.len() <= MAX_REPLY, STOPPED);
                }
                text.push_str(READY);
                self.phase = Phase::Ready;
                return Ok(Some(text));
            }
            _ => anyhow::bail!(STOPPED),
        }
        if matches!(
            self.phase,
            Phase::Initializing {
                bound: true,
                confirmed: true,
                ..
            }
        ) {
            self.phase = Phase::Ready;
            return Ok(Some(READY.to_owned()));
        }
        Ok(None)
    }
}
