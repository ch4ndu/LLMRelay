use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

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
        project_id: Option<String>,
        #[serde(deserialize_with = "Option::deserialize")]
        project_review: Option<ProjectReview>,
        keyboard_requested: bool,
        path: Option<String>,
        allow_limited: bool,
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
            _ => true,
        }
    }

    pub(super) fn id(&self) -> &str {
        match self {
            Self::Open { operation_id, .. } | Self::Limits { operation_id, .. } => operation_id,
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
    pub data: Option<String>,
    pub rows: Option<u16>,
    pub columns: Option<u16>,
}
