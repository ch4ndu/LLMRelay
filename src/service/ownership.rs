use super::reset_state::{Database, Identity};
use super::shutdown::Observation;
use super::*;
use anyhow::ensure;
use base64::Engine;
use serde_json::Value;
use std::collections::BTreeSet;

// The receipt counts roots. The private record also bounds every descendant.
pub(super) const ENTRY_LIMIT: usize = 2048;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub path: PathBuf,
    pub(super) identity: Identity,
    pub(super) parent: Identity,
    pub directory: bool,
    pub bytes: u64,
    pub digest: Option<String>,
}

impl Entry {
    pub fn same_file(&self, other: &Self) -> bool {
        self.path == other.path
            && self.identity == other.identity
            && self.parent == other.parent
            && self.directory == other.directory
    }

    pub fn inspect(path: &Path, digest: bool, deadline: Instant) -> Result<Self> {
        ensure!(
            Instant::now() < deadline && path.is_absolute() && path.to_str().is_some(),
            "Invalid cleanup path or expired review."
        );
        let parent = path.parent().context("Missing cleanup parent.")?;
        let parent_metadata = fs::symlink_metadata(parent)?;
        verify_metadata(&parent_metadata, true, false)?;
        let metadata = fs::symlink_metadata(path)?;
        let directory = metadata.is_dir();
        verify_metadata(&metadata, directory, false)?;
        ensure!(
            directory || metadata.nlink() == 1,
            "Linked files must be kept."
        );
        ensure!(
            fs::canonicalize(path)? == path,
            "Changed or non-canonical cleanup path."
        );
        let identity = Identity::from(&metadata);
        let bytes = if directory { 0 } else { metadata.len() };
        let digest = if digest && !directory {
            let mut file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(path)?;
            ensure!(
                Identity::from(&file.metadata()?) == identity,
                "File changed during review."
            );
            let mut buffer = [0; 64 * 1024];
            let mut hasher = Sha256::new();
            let mut read = 0_u64;
            loop {
                ensure!(Instant::now() < deadline, "Ownership review timed out.");
                let size = file.read(&mut buffer)?;
                if size == 0 {
                    break;
                }
                read += size as u64;
                ensure!(read <= bytes, "File grew during review.");
                hasher.update(&buffer[..size]);
            }
            let after = file.metadata()?;
            ensure!(
                read == bytes
                    && after.nlink() == 1
                    && metadata.ctime() == after.ctime()
                    && metadata.ctime_nsec() == after.ctime_nsec(),
                "File changed during review."
            );
            Some(hex::encode(hasher.finalize()))
        } else {
            None
        };
        Ok(Self {
            path: path.to_owned(),
            identity,
            parent: Identity::from(&parent_metadata),
            directory,
            bytes,
            digest,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Origin {
    Backup {
        path: PathBuf,
        manifest: String,
        digest: String,
    },
    Worktree {
        path: PathBuf,
        project: PathBuf,
        project_id: Identity,
        common: PathBuf,
        common_id: Identity,
        admin: PathBuf,
        head: String,
    },
}

impl Origin {
    pub fn path(&self) -> &Path {
        match self {
            Self::Backup { path, .. } | Self::Worktree { path, .. } => path,
        }
    }

    pub fn roots(&self) -> impl Iterator<Item = &Path> {
        let admin = match self {
            Self::Worktree { admin, .. } => Some(admin.as_path()),
            Self::Backup { .. } => None,
        };
        std::iter::once(self.path()).chain(admin)
    }

    pub fn context_matches(&self, paths: &InstancePaths) -> Result<()> {
        match self {
            Self::Backup { path, .. } => {
                let parent = path.parent().context("Missing backup parent.")?;
                ensure!(
                    !parent.starts_with(&paths.root)
                        && !paths.root.starts_with(parent)
                        && fs::canonicalize(parent)? == parent,
                    "Backup destination changed."
                );
                verify_metadata(&fs::symlink_metadata(parent)?, true, true)?;
            }
            Self::Worktree {
                path,
                project,
                project_id,
                common,
                common_id,
                admin,
                head,
            } => {
                ensure!(
                    path.parent() == Some(paths.artifacts.join("worktrees").as_path())
                        && !project.starts_with(path)
                        && !path.starts_with(project)
                        && !common.starts_with(path)
                        && admin.parent() == Some(common.join("worktrees").as_path())
                        && ((matches!(head.len(), 40 | 64)
                            && head.bytes().all(|b| b.is_ascii_hexdigit()))
                            || head
                                .strip_prefix("ref: refs/heads/agentpane/task-")
                                .is_some_and(|id| id.len() == 20
                                    && id.bytes().all(|b| b.is_ascii_hexdigit()))),
                    "This is not a managed task copy."
                );
                for (root, expected) in [(project, project_id), (common, common_id)] {
                    let metadata = fs::symlink_metadata(root)?;
                    verify_metadata(&metadata, true, false)?;
                    ensure!(
                        fs::canonicalize(root)? == *root && Identity::from(&metadata) == *expected,
                        "The original project or repository identity changed."
                    );
                }
            }
        }
        Ok(())
    }

    pub fn validate(&self, paths: &InstancePaths) -> Result<()> {
        self.context_matches(paths)?;
        match self {
            Self::Backup {
                path,
                manifest,
                digest,
            } => {
                verify_metadata(&fs::symlink_metadata(path)?, true, true)?;
                let data = read_optional(&path.join("manifest.json"), RECORD_LIMIT)?
                    .context("Missing backup manifest.")?;
                let body: serde_json::Value = serde_json::from_slice(&data)?;
                ensure!(
                    hash(&data) == *manifest
                        && body["database_sha256"].as_str() == Some(digest.as_str())
                        && crate::database::backup_matches_source(
                            &data,
                            &crate::database::backup_source_instance(paths)?,
                            fs::symlink_metadata(path.join("database.sqlite3"))?.len()
                        )?,
                    "The backup manifest changed."
                );
            }
            Self::Worktree {
                path,
                common,
                admin,
                head,
                ..
            } => {
                let link = read_text(&path.join(".git"))?;
                ensure!(
                    link == format!("gitdir: {}", admin.display())
                        && read_text(&admin.join("gitdir"))? == path.join(".git").to_string_lossy()
                        && read_text(&admin.join("HEAD"))? == *head
                        && fs::canonicalize(admin.join(read_text(&admin.join("commondir"))?))?
                            == *common,
                    "Git registration changed. Keep the task copy."
                );
                if head.starts_with("ref: ") {
                    crate::workspace::branch::registered(path, common, admin, head)?;
                }
            }
        }
        Ok(())
    }
}

fn read_text(path: &Path) -> Result<String> {
    let data = read_owned_optional(path, 4096, false)?.context("Missing Git registration.")?;
    Ok(String::from_utf8(data)?.trim_end_matches('\n').to_owned())
}

fn desktop_identity(identity: &Value, key: &str) -> bool {
    identity.as_object().is_some_and(|fields| fields.len() == 2)
        && identity["instanceKey"] == key
        && identity["incarnation"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
}

fn uuid(value: &Value) -> Option<uuid::Uuid> {
    let id = value.as_str()?;
    (id.len() == 36)
        .then(|| uuid::Uuid::parse_str(id).ok())
        .flatten()
}

fn draft_fields(kind: &str, fields: &Value, legacy: bool) -> bool {
    let Some(fields) = fields.as_object().filter(|f| !f.is_empty()) else {
        return false;
    };
    let profile = |profile: &Value| {
        profile.as_object().is_some_and(|p| {
            !p.is_empty()
                && p.iter().all(|(name, v)| match name.as_str() {
                    "provider" | "model" | "effort" => v.is_string(),
                    "clearTier" | "useBuiltIn" => kind == "setup" && v.is_boolean(),
                    _ => false,
                })
        })
    };
    fields
        .iter()
        .all(|(name, value)| match (kind, name.as_str()) {
            (
                "ticket",
                "edit" | "role" | "title" | "description" | "criteria" | "configuration"
                | "profile" | "dependency" | "reference",
            )
            | ("setup", "name" | "guidance" | "documentation" | "coverage" | "cmux" | "family")
            | ("checkSuite", "name" | "executable" | "position" | "timeout") => value.is_string(),
            ("ticket", "single" | "main" | "parallel") | ("checkSuite", "enabled") => {
                value.is_boolean()
            }
            ("ticket", "priority") => value.is_i64(),
            ("ticket", "checks" | "regressionChecks") | ("checkSuite", "arguments") => value
                .as_array()
                .is_some_and(|v| v.iter().all(Value::is_string)),
            ("ticket", "roles") | ("setup", "profiles") => {
                value.as_object().is_some_and(|v| v.values().all(profile))
            }
            ("ticket", "writerChoice") | ("setup", "manager") => profile(value),
            ("setup", "commands" | "profileIDs") => value
                .as_object()
                .is_some_and(|v| v.values().all(Value::is_string)),
            ("ticket", "teamPreset") => {
                uuid(&value["id"]).is_some()
                    && value["name"].is_string()
                    && value["revision"]
                        .as_u64()
                        .is_some_and(|n| (1..=u64::from(u32::MAX)).contains(&n))
                    && value.as_object().is_some_and(|o| o.len() == 3)
            }
            ("ticket", "ledgerReference") => {
                ["project_id", "title", "id"]
                    .iter()
                    .all(|k| value[*k].is_string())
                    && value.as_object().is_some_and(|o| o.len() == 3)
            }
            ("ticket", "source") if legacy => {
                value["conversation_id"].is_string()
                    && value.as_object().is_some_and(|o| o.len() == 2)
                    && value["messages"].as_array().is_some_and(|items| {
                        items.iter().all(|m| {
                            m["message_id"].is_string()
                                && m["content_hash"].is_string()
                                && m.as_object().is_some_and(|o| o.len() == 2)
                        })
                    })
            }
            _ => false,
        })
}

pub(super) fn forms_generation(file: &Value) -> Option<u32> {
    match file.as_object()?.len() {
        2 if file["version"] == 1 => Some(1),
        3 if file["journalGeneration"] == 2 && file["formsVersion"] == 2 => Some(2),
        3 if file["journalGeneration"] == 3 && file["formsVersion"] == 3 => Some(3),
        3 if file["journalGeneration"] == 4 && file["formsVersion"] == 4 => Some(4),
        3 if file["journalGeneration"] == 5 && file["formsVersion"] == 5 => Some(5),
        3 if file["journalGeneration"] == 6 && file["formsVersion"] == 6 => Some(6),
        _ => None,
    }
}

fn desktop_forms(file: &Value, key: &str, generation: u32) -> bool {
    let legacy = generation == 1;
    let Some(records) = file["records"].as_array() else {
        return false;
    };
    let mut ids = BTreeSet::new();
    forms_generation(file) == Some(generation)
        && (1..=100).contains(&records.len())
        && records.iter().all(|form| {
            let scope = &form["scope"];
            let Some(kind) = scope["kind"].as_str() else {
                return false;
            };
            uuid(&form["id"]).is_some_and(|id| ids.insert(id))
                && uuid(&form["stamp"]).is_some()
                && form.get("intent").is_none_or(|v| uuid(v).is_some())
                && form
                    .as_object()
                    .is_some_and(|o| o.len() == 4 + usize::from(o.contains_key("intent")))
                && desktop_identity(&scope["identity"], key)
                && ["projectID", "repository", "path"]
                    .iter()
                    .all(|k| scope[*k].as_str().is_some_and(|s| !s.is_empty()))
                && ["baseRevision", "taskID", "setupID", "setupRevision"]
                    .iter()
                    .all(|k| scope[*k].is_string())
                && scope["projectVersion"].as_i64().is_some_and(|v| v >= 0)
                && scope.get("taskVersion").is_none_or(Value::is_i64)
                && scope
                    .as_object()
                    .is_some_and(|o| o.len() == 10 + usize::from(o.contains_key("taskVersion")))
                && if matches!(generation, 5 | 6)
                    && kind == "ticket"
                    && form["fields"].get("startingBranch").is_some()
                {
                    let mut fields = form["fields"].clone();
                    fields
                        .as_object_mut()
                        .and_then(|f| f.remove("startingBranch"))
                        .is_some_and(|v| v.as_str().is_some_and(crate::workspace::branch::valid))
                        && draft_fields(kind, &fields, legacy)
                } else {
                    draft_fields(kind, &form["fields"], legacy)
                }
        })
}

fn desktop_chat_command(generation: Option<u64>, body: &Value) -> bool {
    match generation {
        Some(4) if body["kind"] == "open" => {}
        // Older journals predate native terminals.
        Some(4..=5) if crate::chat::native_command(body) => return false,
        Some(4..=6) => return crate::chat::valid_command(body),
        _ => return false,
    }
    // Inspect the original v4 fields. A keyboard choice never grants text consent.
    let (Some(project), Some(review), Some(path)) = (
        body.get("project_id"),
        body.get("project_review"),
        body.get("path"),
    ) else {
        return false;
    };
    body.as_object().is_some_and(|fields| fields.len() == 9)
        && uuid(&body["operation_id"]).is_some_and(|id| !id.is_nil())
        && body["expected_version"].is_i64()
        && body["title"].is_string()
        && body["keyboard_requested"].is_boolean()
        && body["allow_limited"] == true
        && if project.is_null() {
            review.is_null() && (path.is_null() || path.is_string())
        } else {
            project.as_str().is_some_and(|id| !id.is_empty())
                && path.is_null()
                && review.as_object().is_some_and(|fields| fields.len() == 4)
                && review["version"]
                    .as_i64()
                    .is_some_and(|version| version > 0)
                && review["repository_path"]
                    .as_str()
                    .is_some_and(|p| Path::new(p).is_absolute())
                && review["repository_identity"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty())
                && review["display_name"]
                    .as_str()
                    .is_some_and(|name| !name.is_empty())
        }
}

fn desktop_pending(file: &Value, key: &str, legacy: bool) -> bool {
    let target_review = file["request"]["body"]["kind"] == "target_review";
    if !desktop_identity(&file["identity"], key)
        || uuid(&file[if legacy { "id" } else { "mutationID" }]).is_none()
        || ![
            "revision",
            "projectID",
            "taskID",
            "operationID",
            "title",
            "detail",
        ]
        .iter()
        .all(|k| file[*k].is_string())
        || !file.as_object().is_some_and(|fields| {
            fields.iter().all(|(name, value)| match name.as_str() {
                "id" => legacy,
                "mutationID" | "journalGeneration" => !legacy,
                "identity" | "revision" | "projectID" | "taskID" | "operationID" | "title"
                | "detail" | "request" | "requestHash" => true,
                "savedAt" | "draftVersion" => value.is_i64(),
                "formID" => uuid(value).is_some(),
                "reconciliationID" if legacy => uuid(value).is_some(),
                "formPhase" => {
                    file.get("formID").is_some()
                        && matches!(value.as_str(), Some("preparing" | "refused" | "confirmed"))
                }
                "schedulePaused" => value.is_boolean(),
                "paneGeneration" => value.is_string(),
                "conversationHash" if legacy => value.is_string(),
                "ticketReview" => value.as_str().is_some_and(|s| {
                    base64::engine::general_purpose::STANDARD
                        .decode(s)
                        .is_ok_and(|digest| !target_review || digest.len() == 32)
                }),
                "runtimeReview" => {
                    value.as_object().is_some_and(|o| o.len() == 3)
                        && value["configurationID"].is_string()
                        && value["configurationHash"].is_string()
                        && value["adapters"]
                            .as_object()
                            .is_some_and(|o| o.values().all(Value::is_string))
                }
                "process" if legacy => {
                    value.as_object().is_some_and(|o| o.len() == 3)
                        && ["conversation", "generation", "session"]
                            .iter()
                            .all(|k| value[*k].as_str().is_some_and(|id| !id.is_empty()))
                }
                _ => false,
            })
        })
    {
        return false;
    }
    // Inspection-only receipts omit both fields. Never replay a request to validate it.
    let Some(request) = file.get("request") else {
        return file.get("requestHash").is_none()
            && file.get("process").is_none()
            && file.get("reconciliationID").is_none();
    };
    let body = &request["body"];
    let Some(path) = request["path"].as_str() else {
        return false;
    };
    let kind = body["kind"].as_str().unwrap_or_default();
    if (kind.is_empty() && path != "/api/ledger/memory")
        || (file.get("process").is_some() && (path, kind) != ("/api/operation", "conversation"))
        || (file.get("reconciliationID").is_some()
            && (file.get("process").is_none() || file["reconciliationID"] == file["operationID"]))
    {
        return false;
    }
    let operation = match (path, kind) {
        ("/api/chat/command", _)
            if !legacy && desktop_chat_command(file["journalGeneration"].as_u64(), body) =>
        {
            body
        }
        ("/api/operation", "workflow") => {
            let command = &body["command"];
            if !legacy && command.get("conversation_source").is_some() {
                return false;
            }
            command
        }
        ("/api/operation", "conversation") if !legacy => return false,
        ("/api/operation", "conversation") => {
            let op = &body["operation"];
            let input = if op["action"] == "create_profile" {
                &op["input"]
            } else {
                op
            };
            if !serde_json::to_vec(input)
                .is_ok_and(|bytes| file["conversationHash"] == hash(&bytes))
            {
                return false;
            }
            input
        }
        ("/api/knowledge/command", "mutate") | ("/api/command", "prepare_next_run_knowledge") => {
            &body["request"]
        }
        (
            "/api/operation"
            | "/api/command"
            | "/api/knowledge/command"
            | "/api/delivery/command"
            | "/api/ledger/memory"
            | "/api/ledger/correction",
            _,
        ) => body,
        _ => return false,
    };
    let branch_generation = matches!(file["journalGeneration"].as_u64(), Some(5 | 6));
    if target_review {
        let Ok(command) = crate::delivery::target::wire::command(path, body) else {
            return false;
        };
        if file["journalGeneration"] != 6
            || key.is_empty()
            || file["projectID"] != command.target.project_id
            || file["taskID"] != command.target.task_id
            || file["ticketReview"].is_null()
            || file["title"] == ""
            || file["detail"] == ""
            || [
                "formID",
                "draftVersion",
                "schedulePaused",
                "runtimeReview",
                "paneGeneration",
            ]
            .iter()
            .any(|name| file.get(*name).is_some())
        {
            return false;
        }
    } else if operation["kind"] == "target_review"
        || (path == "/api/delivery/command"
            && (!branch_generation || !crate::delivery::valid_command(operation)))
    {
        return false;
    }
    if (operation.get("edits").is_some()
        && (file["journalGeneration"] != 6 || operation["kind"] != "approve_workspace_setup"))
        || (operation.get("allow_input").is_some()
            && (file["journalGeneration"] != 6 || path != "/api/delivery/command"))
    {
        return false;
    }
    if operation["kind"] == "set_delivery_repository"
        && (path != "/api/command"
            || !branch_generation
            || operation["project_id"] != file["projectID"]
            || operation["expected_version"].as_i64().is_none_or(|v| v < 0)
            || !operation["repository"]
                .as_str()
                .is_some_and(crate::delivery::valid_repository)
            || serde_json::from_value::<crate::domain::HumanCommand>(operation.clone()).is_err())
    {
        return false;
    }
    if operation["kind"] == "set_starting_branch"
        && (path != "/api/command"
            || !branch_generation
            || operation["project_id"] != file["projectID"]
            || operation["expected_version"].as_i64().is_none_or(|v| v < 0)
            || !operation["branch"]
                .as_str()
                .is_some_and(crate::workspace::branch::valid)
            || serde_json::from_value::<crate::domain::HumanCommand>(operation.clone()).is_err())
    {
        return false;
    }
    if operation.get("starting_branch").is_some()
        && (!branch_generation
            || !matches!(
                operation["kind"].as_str(),
                Some(
                    "create_task"
                        | "convert_idea"
                        | "convert_chat_idea"
                        | "approve_workspace_setup"
                )
            )
            || !operation["starting_branch"]
                .as_str()
                .is_some_and(crate::workspace::branch::valid))
    {
        return false;
    }
    if matches!(
        operation["kind"].as_str(),
        Some("save_chat_plan" | "approve_chat_plan" | "create_chat_drafts" | "convert_chat_idea")
    ) {
        let Ok(command) =
            serde_json::from_value::<crate::domain::WorkflowCommand>(operation.clone())
        else {
            return false;
        };
        let decision = matches!(
            operation["kind"].as_str(),
            Some("approve_chat_plan" | "create_chat_drafts")
        );
        if legacy
            || file["journalGeneration"] != 6
            || path != "/api/operation"
            || kind != "workflow"
            || body.as_object().is_none_or(|fields| fields.len() != 2)
            || file["taskID"] != ""
            || file.get("formID").is_some()
            || !file["ticketReview"].as_str().is_some_and(|value| {
                base64::engine::general_purpose::STANDARD
                    .decode(value)
                    .is_ok_and(|bytes| bytes.len() == 32 || (decision && bytes.len() == 64))
            })
            || command
                .chat_plan_thread()
                .is_none_or(|t| file["projectID"] != t.project_id)
            || crate::workflow::chat_plans::validate(&command).is_err()
        {
            return false;
        }
    }
    if matches!(
        operation["kind"].as_str(),
        Some("save_ideas" | "delete_idea" | "convert_idea")
    ) && (path != "/api/operation"
        || kind != "workflow"
        || !matches!(file["journalGeneration"].as_u64(), Some(4..=6))
        || uuid(&operation["operation_id"]).is_none()
        || serde_json::from_value::<crate::domain::WorkflowCommand>(operation.clone()).is_err())
    {
        return false;
    }
    if (operation["kind"] == "replace_reviewer"
        && !matches!(file["journalGeneration"].as_u64(), Some(3..=6)))
        || (operation["kind"] == "approve_workspace_setup"
            && (!branch_generation || !crate::workspace::setup::valid_approval(operation)))
        || (operation["kind"] == "resume_review_commit"
            && (!branch_generation || !crate::delivery::round::valid_resume(operation)))
        || (operation["kind"] == "cleanup_workspace"
            && (file["journalGeneration"] != 6
                || !crate::workspace::cleanup::valid_command(operation)))
        || (operation.get("allow_commit_hooks").is_some()
            && operation["kind"] != "approve_workspace_setup")
        || (matches!(
            operation["kind"].as_str(),
            Some(
                "start_task"
                    | "approve_workspace_setup"
                    | "resume_review_commit"
                    | "cleanup_workspace"
                    | "withdraw_start"
                    | "end_task"
                    | "retry_end_task"
                    | "redirect_dependency"
            )
        ) && (path != "/api/command"
            || !matches!(file["journalGeneration"].as_u64(), Some(4..=6))
            || serde_json::from_value::<crate::domain::HumanCommand>(operation.clone()).is_err()
            || operation["task_id"] != file["taskID"]
            || !operation["task_id"]
                .as_str()
                .is_some_and(|id| !id.trim().is_empty() && id.len() <= 256)
            || operation["expected_version"]
                .as_i64()
                .is_none_or(|version| version <= 0)))
    {
        return false;
    }
    let payload = serde_json::json!({
        "body": body, "incarnation": file["identity"]["incarnation"], "method": "POST", "path": path
    });
    request.as_object().is_some_and(|o| o.len() == 2)
        && body.as_object().is_some_and(|o| !o.is_empty())
        && (operation["operation_id"]
            .as_str()
            .is_some_and(|id| !id.trim().is_empty() && id.len() <= 128)
            || (path == "/api/operation"
                && matches!(kind, "provider_validation_cancel" | "snapshot_freeze")))
        && file["operationID"] == operation["operation_id"].as_str().unwrap_or_default()
        && serde_json::to_vec(&payload).is_ok_and(|bytes| {
            bytes.len() <= 1024 * 1024 - 4096
                && file["requestHash"]
                    == base64::engine::general_purpose::STANDARD.encode(Sha256::digest(bytes))
        })
}

pub(super) fn desktop_owned(name: &str, bytes: &[u8], key: &str, evidence: &Observation) -> bool {
    fn sensitive(value: &Value) -> bool {
        match value {
            Value::Array(items) => items.iter().any(sensitive),
            Value::Object(fields) => fields.iter().any(|(name, value)| {
                matches!(
                    name.to_ascii_lowercase().as_str(),
                    "password"
                        | "access_token"
                        | "refresh_token"
                        | "api_key"
                        | "authorization_header"
                        | "client_secret"
                        | "token"
                        | "session_token"
                        | "cookie"
                        | "credentials"
                        | "private_key"
                        | "bootstrap_token"
                ) || sensitive(value)
            }),
            _ => false,
        }
    }
    let Ok(file) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    if sensitive(&file) {
        return false;
    }
    // Only a sealed v1 folder can own the retired draft and request encodings.
    let generation = match evidence.schema {
        Some(1) if file.get("journalGeneration").is_none() => 1,
        Some(version @ 2..=6) if file["journalGeneration"] == version => version,
        _ => return false,
    };
    match name {
        "forms.json" => desktop_forms(&file, key, generation),
        "pending.json" => desktop_pending(&file, key, generation == 1),
        _ => false,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Created {
    pub origin: Origin,
    pub entries: Vec<Entry>,
}

#[derive(Debug, thiserror::Error)]
#[error("The ownership inventory exceeds the cleanup limit.")]
pub(super) struct InventoryLimit;

pub(super) fn incomplete_inventory(error: &anyhow::Error) -> bool {
    error.is::<InventoryLimit>()
        || error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() != std::io::ErrorKind::NotFound)
}

fn collect(root: &Path, deadline: Instant, entries: &mut Vec<Entry>) -> Result<()> {
    collect_entries(root, deadline, entries, ENTRY_LIMIT)
}

fn collect_entries(
    root: &Path,
    deadline: Instant,
    entries: &mut Vec<Entry>,
    limit: usize,
) -> Result<()> {
    let mut pending = vec![root.to_owned()];
    while let Some(path) = pending.pop() {
        ensure!(entries.len() < limit, InventoryLimit);
        ensure!(Instant::now() < deadline, "Ownership review timed out.");
        let entry = Entry::inspect(&path, false, deadline)?;
        if entry.directory {
            for child in fs::read_dir(path)? {
                let child = child?;
                ensure!(entries.len() + pending.len() + 1 < limit, InventoryLimit);
                pending.push(child.path());
            }
        }
        entries.push(entry);
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewedEntry {
    pub entry: Entry,
    pub mode: u32,
    changed: Option<(i64, i64)>,
}

#[derive(Debug, thiserror::Error)]
#[error("Close the file or directory and review the task copy again.")]
struct BusyPin;

// Only pin can return BusyPin, before unlinkat. Never retry a filesystem effect.
fn retry_busy_pin(
    deadline: Instant,
    mut result: Result<()>,
    mut recheck: impl FnMut(Instant) -> Result<()>,
) -> Result<()> {
    let until = deadline.min(Instant::now() + Duration::from_millis(4));
    for _ in 0..2 {
        if !matches!(&result, Err(error) if error.is::<BusyPin>())
            || Instant::now() + Duration::from_millis(1) >= until
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
        if Instant::now() >= until {
            break;
        }
        result = recheck(until);
    }
    result
}

impl ReviewedEntry {
    fn check_review_use(&self, deadline: Instant) -> Result<()> {
        #[cfg(all(target_os = "macos", target_pointer_width = "64"))]
        if self.entry.directory {
            // Child vnodes keep nonempty directories busy for FSIOC_FD_ONLY_OPEN_ONCE.
            let nonempty = fs::read_dir(&self.entry.path)?
                .next()
                .transpose()?
                .is_some();
            if nonempty {
                unsafe extern "C" {
                    fn proc_listpidspath(
                        kind: u32,
                        info: u32,
                        path: *const libc::c_char,
                        flags: u32,
                        buffer: *mut libc::c_void,
                        size: libc::c_int,
                    ) -> libc::c_int;
                }
                const PROC_UID_ONLY: u32 = 4;
                let path = std::ffi::CString::new(self.entry.path.as_os_str().as_encoded_bytes())?;
                let mut slot: libc::c_int = 0;
                // SAFETY: the terminated path and one writable slot live through this call.
                let used = unsafe {
                    proc_listpidspath(
                        PROC_UID_ONLY,
                        libc::geteuid(),
                        path.as_ptr(),
                        0,
                        (&mut slot as *mut libc::c_int).cast(),
                        std::mem::size_of_val(&slot) as libc::c_int,
                    )
                };
                let meta = fs::symlink_metadata(&self.entry.path)?;
                ensure!(
                    used == 0
                        && meta.is_dir()
                        && self.entry.identity == Identity::from(&meta)
                        && self.mode == meta.mode(),
                    "Close the directory and review the task copy again."
                );
                return Ok(());
            }
        }
        retry_busy_pin(deadline, self.pin().map(drop), |until| {
            ensure!(
                Entry::inspect(&self.entry.path, true, until)? == self.entry,
                "The reviewed workspace entry changed."
            );
            drop(self.pin()?);
            ensure!(Instant::now() < until, "Ownership review timed out.");
            Ok(())
        })
    }

    pub(super) fn pin(&self) -> Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&self.entry.path)?;
        let meta = file.metadata()?;
        ensure!(
            self.entry.identity == Identity::from(&meta)
                && self.mode == meta.mode()
                && self.changed == (!meta.is_dir()).then(|| (meta.ctime(), meta.ctime_nsec()))
                && (meta.is_dir() || (meta.nlink() == 1 && meta.len() == self.entry.bytes)),
            "The reviewed workspace entry changed."
        );
        #[cfg(all(target_os = "macos", target_pointer_width = "64"))]
        {
            unsafe extern "C" {
                fn ffsctl(
                    fd: libc::c_int,
                    request: libc::c_ulong,
                    data: *mut libc::c_void,
                    options: u32,
                ) -> libc::c_int;
            }
            // Darwin FSIOC_FD_ONLY_OPEN_ONCE checks use at this instant only.
            let mut data = 0_u32;
            let status = unsafe {
                ffsctl(
                    file.as_raw_fd(),
                    0xc0044115,
                    (&mut data as *mut u32).cast(),
                    0,
                )
            };
            if status == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EBUSY) {
                return Err(BusyPin.into());
            }
            ensure!(
                status == 0,
                "Close the file or directory and review the task copy again."
            );
            Ok(file)
        }
        #[cfg(not(all(target_os = "macos", target_pointer_width = "64")))]
        bail!("Cannot verify exclusive file use on this system.")
    }

    pub(crate) fn unlink(&self, deadline: Instant) -> Result<()> {
        let unlink = |until| removal::unlink_reviewed(&self.entry, until, Some(self)).map(|_| ());
        retry_busy_pin(deadline, unlink(deadline), unlink)
    }

    pub(crate) fn check_parent(&self) -> Result<()> {
        let parent = self
            .entry
            .path
            .parent()
            .context("Missing workspace parent.")?;
        ensure!(
            parent.canonicalize()? == parent
                && Identity::from(&fs::symlink_metadata(parent)?) == self.entry.parent,
            "The workspace parent changed."
        );
        Ok(())
    }
}

pub(crate) fn freeze_tree(
    root: &Path,
    deadline: Instant,
    check_use: bool,
) -> Result<Vec<ReviewedEntry>> {
    let mut entries = Vec::new();
    collect_entries(root, deadline, &mut entries, 32_768)?;
    let device = fs::symlink_metadata(root)?.dev();
    entries.sort_unstable_by(|a, b| b.path.cmp(&a.path));
    entries
        .into_iter()
        .map(|old| {
            let meta = fs::symlink_metadata(&old.path)?;
            let entry = Entry::inspect(&old.path, true, deadline)?;
            ensure!(
                meta.dev() == device && old.same_file(&entry) && old.bytes == entry.bytes,
                "The task copy changed during review."
            );
            let reviewed = ReviewedEntry {
                entry,
                mode: meta.mode(),
                changed: (!meta.is_dir()).then(|| (meta.ctime(), meta.ctime_nsec())),
            };
            if check_use {
                reviewed.check_review_use(deadline)?;
            }
            Ok(reviewed)
        })
        .collect()
}

impl Created {
    pub fn check_storage(&self, paths: &InstancePaths) -> Result<()> {
        self.origin.context_matches(paths)?;
        for root in self.origin.roots() {
            let entry = self
                .entries
                .iter()
                .find(|entry| entry.path == root && entry.directory)
                .context("Missing recorded cleanup root.")?;
            if matches!(&self.origin, Origin::Backup { .. }) {
                let parent = root.parent().context("Missing backup directory.")?;
                ensure!(
                    Identity::from(&fs::symlink_metadata(parent)?) == entry.parent,
                    "The original backup location is unavailable. Reconnect it before cleanup."
                );
            }
        }
        Ok(())
    }

    pub fn inspect(paths: &InstancePaths, origin: Origin, deadline: Instant) -> Result<Self> {
        origin.validate(paths)?;
        let mut entries = Vec::new();
        collect(origin.path(), deadline, &mut entries)?;
        match &origin {
            Origin::Backup { path, .. } => {
                ensure!(
                    entries.len() == 3
                        && entries.iter().all(|e| e.path == *path
                            || e.path == path.join("database.sqlite3")
                            || e.path == path.join("manifest.json")),
                    "The backup contains other files. Keep it."
                );
            }
            Origin::Worktree { path, admin, .. } => {
                let first = entries.len();
                collect(admin, deadline, &mut entries)?;
                ensure!(
                    crate::workspace::worktree_lock(path, admin)?
                        != crate::workspace::WorktreeLock::Personal,
                    "This Git registration has a personal lock. Unlock it in Git before removal."
                );
                for entry in &entries[first..] {
                    let name = entry
                        .path
                        .strip_prefix(admin)?
                        .to_str()
                        .context("Invalid Git path.")?;
                    // Git 2.50 can create an empty refs directory. Every child is checked separately.
                    ensure!(
                        (name == "refs" && entry.directory)
                            || matches!(
                                name,
                                "" | "HEAD"
                                    | "index"
                                    | "ORIG_HEAD"
                                    | "commondir"
                                    | "gitdir"
                                    | "locked"
                                    | "logs"
                                    | "logs/HEAD"
                                    | "agentpane-owner"
                                    | "agentpane-attached"
                                    | "agentpane-transfer"
                            ),
                        "Unknown Git registration file."
                    );
                }
            }
        }
        entries.sort_by(|a, b| b.path.cmp(&a.path));
        Ok(Self { origin, entries })
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    root: PathBuf,
    database: Option<Identity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    initialized_folder: Option<Identity>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    task_owners: std::collections::BTreeMap<PathBuf, String>,
    items: Vec<Created>,
}

fn registry(home: &Path, paths: &InstancePaths) -> Result<Registry> {
    let file = shutdown::record(home, paths, "created.json")?;
    let registry: Registry = shutdown::read(home, &file)?.unwrap_or_else(|| Registry {
        root: paths.root.clone(),
        ..Registry::default()
    });
    ensure!(
        registry.root == paths.root && registry.items.len() <= 256,
        "Untrusted creation inventory."
    );
    Ok(registry)
}

// A pending restart must publish a database with the writer's schema. Keep
// its creation identity for the first host, without claiming a clean close.
pub(super) fn initialize_target(
    home: &Path,
    paths: &InstancePaths,
    owner: &InstanceLock,
    deadline: Instant,
) -> Result<Database> {
    owner.validate(paths)?;
    let file = shutdown::record(home, paths, "created.json")?;
    ensure!(
        !file.try_exists()? && shutdown::observation(home, paths)?.is_none(),
        "The new workspace already has creation or launch records."
    );
    shutdown::preflight(paths)?;
    let folder = Identity::from(&fs::symlink_metadata(&paths.root)?);
    let store = Store::create_service(&paths.database)?;
    let database = Identity::from(&fs::symlink_metadata(&paths.database)?);
    drop(store);
    sync_dir(&paths.state)?;
    let db = super::reset_state::physical_database(paths, deadline)?;
    owner.validate(paths)?;
    ensure!(
        db.state == "compatible"
            && db.identity == Some(database)
            && db.seal.is_some()
            && Identity::from(&fs::symlink_metadata(&paths.root)?) == folder,
        "The new database changed during preparation."
    );
    shutdown::save(
        home,
        &file,
        &Registry {
            root: paths.root.clone(),
            database: Some(database),
            initialized_folder: Some(folder),
            task_owners: Default::default(),
            items: Vec::new(),
        },
    )?;
    Ok(db)
}

pub(super) fn initialized_here(
    home: &Path,
    paths: &InstancePaths,
    folder: Identity,
    database: Identity,
) -> bool {
    registry(home, paths)
        .is_ok_and(|r| r.initialized_folder == Some(folder) && r.database == Some(database))
}

pub(crate) fn backup_directories(
    home: &Path,
    paths: &InstancePaths,
    roots: &mut BTreeSet<PathBuf>,
    deadline: Instant,
) -> Result<()> {
    for item in registry(home, paths)?.items {
        if let Origin::Backup { path, .. } = &item.origin {
            ensure!(Instant::now() < deadline, "Backup review timed out.");
            roots.insert(
                path.parent()
                    .context("Missing backup directory.")?
                    .to_owned(),
            );
            item.check_storage(paths)?;
        }
    }
    Ok(())
}

pub(super) fn remember(home: &Path, paths: &InstancePaths, origin: Origin) -> Result<()> {
    let Some(evidence) = shutdown::observation(home, paths)? else {
        return Ok(());
    };
    ensure!(
        Identity::from(&fs::symlink_metadata(&paths.root)?) == evidence.folder
            && Identity::from(&fs::symlink_metadata(&paths.database)?) == evidence.database,
        "The database changed before creation could be recorded."
    );
    let item = Created::inspect(paths, origin, Instant::now() + Duration::from_secs(2))?;
    let _lock = reset::lock_existing(&shutdown::record(home, paths, "created.lock")?, true)?;
    let mut registry = registry(home, paths)?;
    ensure!(
        registry.database.is_none_or(|db| db == evidence.database),
        "Previous ownership retained."
    );
    registry.database = Some(evidence.database);
    registry
        .items
        .retain(|entry| entry.origin.path().try_exists().unwrap_or(true));
    ensure!(
        registry.items.len() < 256
            && !registry
                .items
                .iter()
                .any(|e| e.origin.path() == item.origin.path()),
        "Existing creation records retained."
    );
    registry.items.push(item);
    shutdown::save(
        home,
        &shutdown::record(home, paths, "created.json")?,
        &registry,
    )
}

pub(super) fn backup_origin(snapshot: &serde_json::Value) -> Result<Origin> {
    let path = PathBuf::from(
        snapshot["backup"]
            .as_str()
            .context("Missing backup path.")?,
    );
    let bytes = read_optional(&path.join("manifest.json"), RECORD_LIMIT)?
        .context("Missing backup manifest.")?;
    let digest = snapshot["database_sha256"]
        .as_str()
        .context("Missing verified snapshot digest.")?
        .to_owned();
    Ok(Origin::Backup {
        path,
        manifest: hash(&bytes),
        digest,
    })
}

pub(crate) fn remember_backup(paths: &InstancePaths, snapshot: &serde_json::Value) {
    if !cfg!(target_os = "macos") {
        return;
    }
    let result =
        owner_identity().and_then(|(home, _, _)| remember(&home, paths, backup_origin(snapshot)?));
    if let Err(error) = result {
        tracing::warn!(%error, "Backup retained without cleanup authorization");
    }
}

pub(super) fn worktree_origin(
    repository: &crate::workspace::RepositoryInfo,
    path: &Path,
) -> Result<Origin> {
    let link = read_text(&path.join(".git"))?;
    let admin = PathBuf::from(
        link.strip_prefix("gitdir: ")
            .context("Missing Git worktree registration.")?,
    );
    let common = repository.common_directory.clone();
    Ok(Origin::Worktree {
        path: path.to_owned(),
        project: repository.root.clone(),
        project_id: Identity::from(&fs::symlink_metadata(&repository.root)?),
        common_id: Identity::from(&fs::symlink_metadata(&common)?),
        common,
        head: read_text(&admin.join("HEAD"))?,
        admin,
    })
}

fn task_observation(home: &Path, paths: &InstancePaths) -> Result<Option<Observation>> {
    let observed = shutdown::observation(home, paths)?;
    ensure!(
        observed.is_some()
            || (!paths.instance_file.try_exists()?
                && !shutdown::record(home, paths, "created.json")?.try_exists()?),
        "The recorded workspace owner is missing. Keep the task copy."
    );
    Ok(observed)
}

pub(crate) fn restored_database(
    paths: &InstancePaths,
    previous: Option<(u64, u64)>,
    staged: (u64, u64),
) -> Result<()> {
    if !cfg!(target_os = "macos") {
        return Ok(());
    }
    let (home, _, _) = owner_identity()?;
    let Some(mut observation) = task_observation(&home, paths)? else {
        return Ok(());
    };
    let metadata = fs::symlink_metadata(&paths.database)?;
    let installed = Identity::from(&metadata);
    ensure!(
        staged == (metadata.dev(), metadata.ino())
            && observation.folder == Identity::from(&fs::symlink_metadata(&paths.root)?),
        "The restored database or instance folder changed."
    );
    let prior = previous.map(|(device, inode)| Identity::restored(device, inode));
    let mut recorded = registry(&home, paths)?;
    ensure!(
        (Some(observation.database) == prior || observation.database == installed)
            && (recorded.database == prior
                || recorded.database == Some(installed)
                || (recorded.database.is_none()
                    && recorded.items.is_empty()
                    && recorded.task_owners.is_empty())),
        "Check the prior instance ownership before releasing restore."
    );
    if recorded.database.is_some() && recorded.database != Some(installed) {
        recorded.database = Some(installed);
        recorded.initialized_folder = None;
        shutdown::save(
            &home,
            &shutdown::record(&home, paths, "created.json")?,
            &recorded,
        )?;
    }
    if observation.database != installed {
        observation.database = installed;
        observation.created = false;
        observation.stopped = None;
        observation.seal = None;
        observation.schema = None;
        observation.ownership_sha256 = None;
        shutdown::save(
            &home,
            &shutdown::record(&home, paths, "host.json")?,
            &observation,
        )?;
    }
    Ok(())
}

pub(crate) fn retained_generation(paths: &InstancePaths, path: &Path, proof: &str) -> Result<()> {
    if cfg!(target_os = "macos") {
        let (home, _, _) = owner_identity()?;
        if let Some(observation) = task_observation(&home, paths)? {
            let recorded = registry(&home, paths)?;
            ensure!(
                recorded.database == Some(observation.database)
                    && observation.database
                        == Identity::from(&fs::symlink_metadata(&paths.database)?)
                    && observation.folder == Identity::from(&fs::symlink_metadata(&paths.root)?)
                    && recorded
                        .task_owners
                        .get(path)
                        .is_some_and(|saved| saved == proof),
                "The recorded task generation is unavailable."
            );
        }
    }
    Ok(())
}

pub(crate) fn retirement_directory(paths: &InstancePaths) -> Result<PathBuf> {
    if cfg!(target_os = "macos") {
        let (home, _, _) = owner_identity()?;
        if task_observation(&home, paths)?.is_some() {
            return shutdown::record(&home, paths, "workspace-retirements");
        }
    }
    Ok(paths.root.join("workspace-retirements"))
}

pub(crate) fn verify_task_origin(
    paths: &InstancePaths,
    repository: &crate::workspace::RepositoryInfo,
    path: &Path,
    proof: &str,
) -> Result<()> {
    verify_worktree_origin(paths, repository, path, Some(proof))
}

// Validation copies have a creation record but no task generation.
pub(crate) fn verify_worktree_origin(
    paths: &InstancePaths,
    repository: &crate::workspace::RepositoryInfo,
    path: &Path,
    proof: Option<&str>,
) -> Result<()> {
    let origin = worktree_origin(repository, path)?;
    origin.validate(paths)?;
    if cfg!(target_os = "macos") {
        let (home, _, _) = owner_identity()?;
        if let Some(observation) = task_observation(&home, paths)? {
            let recorded = registry(&home, paths)?;
            ensure!(
                recorded.database == Some(observation.database)
                    && observation.database
                        == Identity::from(&fs::symlink_metadata(&paths.database)?)
                    && observation.folder == Identity::from(&fs::symlink_metadata(&paths.root)?),
                "The workspace owner changed."
            );
            ensure!(
                proof.is_none_or(|proof| recorded
                    .task_owners
                    .get(path)
                    .is_some_and(|saved| saved == proof)),
                "The saved task workspace generation changed."
            );
            let created = recorded
                .items
                .iter()
                .find(|item| item.origin == origin)
                .context("Keep this task copy. Its creation record is missing.")?;
            check_registration(created, &origin)?;
        }
    }
    Ok(())
}

pub(crate) fn task_inventory(
    root: &Path,
    known: &BTreeSet<String>,
    private: &BTreeSet<String>,
) -> Result<crate::workspace::cleanup::Inventory> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut entries = Vec::new();
    // A fresh review can exceed the sealed reset record. Never persist this list.
    collect_entries(root, deadline, &mut entries, 32_768)?;
    entries.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    let mut inventory = crate::workspace::cleanup::Inventory::default();
    let mut digest = Sha256::new();
    let device = fs::symlink_metadata(root)?.dev();
    for entry in entries {
        let relative = entry
            .path
            .strip_prefix(root)?
            .to_str()
            .context("Invalid workspace name.")?;
        if relative.is_empty() || relative == ".git" {
            continue;
        }
        ensure!(
            !relative.split('/').any(|s| s.eq_ignore_ascii_case(".git")),
            "Keep this copy. It contains another Git registration."
        );
        let metadata = fs::symlink_metadata(&entry.path)?;
        ensure!(
            metadata.dev() == device && Identity::from(&metadata) == entry.identity,
            "The task copy changed during review."
        );
        if entry.directory {
            let prefix = format!("{relative}/");
            if !known
                .range(prefix.clone()..)
                .next()
                .is_some_and(|name| name.starts_with(&prefix))
            {
                inventory.extra_directories += 1;
            }
        } else {
            let (count, bytes) = if known.contains(relative) || private.contains(relative) {
                (&mut inventory.known_files, &mut inventory.known_bytes)
            } else {
                (&mut inventory.extra_files, &mut inventory.extra_bytes)
            };
            *count += 1;
            *bytes = bytes
                .checked_add(entry.bytes)
                .context("Workspace size overflow.")?;
        }
        let current = Entry::inspect(&entry.path, true, deadline)?;
        ensure!(
            entry.same_file(&current) && entry.bytes == current.bytes,
            "The task copy changed during review."
        );
        digest.update(serde_json::to_vec(&(current, metadata.mode()))?);
    }
    inventory.fingerprint = hex::encode(digest.finalize());
    Ok(inventory)
}

fn check_registration(item: &Created, origin: &Origin) -> Result<()> {
    let Origin::Worktree { path, admin, .. } = origin else {
        bail!("Expected a task worktree.");
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    for path in [
        path.clone(),
        admin.clone(),
        path.join(".git"),
        admin.join("gitdir"),
        admin.join("commondir"),
    ] {
        let current = Entry::inspect(&path, false, deadline)?;
        ensure!(
            item.entries.iter().any(|e| e.same_file(&current)),
            "The task worktree was replaced."
        );
    }
    let refs = admin.join("refs");
    if let Some(saved) = item.entries.iter().find(|entry| entry.path == refs) {
        let current = Entry::inspect(&refs, false, deadline)?;
        ensure!(
            current.directory && saved.same_file(&current) && fs::read_dir(&refs)?.next().is_none(),
            "The Git registration changed. Keep the task copy and check recovery."
        );
    } else {
        ensure!(
            matches!(fs::symlink_metadata(&refs), Err(error) if error.kind() == std::io::ErrorKind::NotFound),
            "The Git registration changed. Keep the task copy and check recovery."
        );
    }
    Ok(())
}

pub(crate) fn record_branch(
    repository: &crate::workspace::RepositoryInfo,
    path: &Path,
    proof: &str,
    fresh: bool,
) -> Result<()> {
    if !cfg!(target_os = "macos") {
        return Ok(());
    }
    let root = path.ancestors().nth(3).context("Missing workspace root.")?;
    if path.parent() != Some(root.join("artifacts/worktrees").as_path()) {
        return Ok(());
    }
    let (home, _, _) = owner_identity()?;
    let paths = InstancePaths::for_workspace_review(root)?;
    let Some(observation) = task_observation(&home, &paths)? else {
        return Ok(());
    };
    let _lock = reset::lock_existing(&shutdown::record(&home, &paths, "created.lock")?, true)?;
    let mut registry = registry(&home, &paths)?;
    let item = registry
        .items
        .iter_mut()
        .find(|i| i.origin.path() == path)
        .context("AgentPane could not confirm the Git registration. Keep the task copy and check recovery.")?;
    ensure!(
        registry.database == Some(observation.database)
            && Identity::from(&fs::symlink_metadata(&paths.database)?) == observation.database
            && Identity::from(&fs::symlink_metadata(&paths.root)?) == observation.folder,
        "The workspace owner changed."
    );
    let origin = worktree_origin(repository, path)?;
    origin.validate(&paths)?;
    check_registration(item, &origin)?;
    if fresh {
        ensure!(
            item.origin == origin
                && registry
                    .task_owners
                    .insert(path.to_owned(), proof.to_owned())
                    .is_none(),
            "Keep the existing task workspace. Its generation cannot be reused."
        );
    } else {
        ensure!(
            registry
                .task_owners
                .get(path)
                .is_some_and(|saved| saved == proof),
            "The task worktree has no matching generation."
        );
    }
    item.origin = origin;
    shutdown::save(
        &home,
        &shutdown::record(&home, &paths, "created.json")?,
        &registry,
    )
    .context("Could not save the Git registration. Keep the task copy and check recovery.")
}

pub(crate) fn remember_worktree(repository: &crate::workspace::RepositoryInfo, path: &Path) {
    if !cfg!(target_os = "macos") {
        return;
    }
    let Some(root) = path.ancestors().nth(3) else {
        return;
    };
    if path.parent() != Some(root.join("artifacts/worktrees").as_path()) {
        return;
    }
    let result = owner_identity().and_then(|(home, _, _)| {
        let paths = InstancePaths::for_workspace_review(root)?;
        remember(&home, &paths, worktree_origin(repository, path)?)
    });
    if let Err(error) = result {
        tracing::warn!(%error, "Task copy retained without cleanup authorization");
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Ownership {
    pub version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_clear: Option<bool>,
    pub evidence: Observation,
    pub inventory: String,
    pub items: Vec<Created>,
    pub excluded: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub private: Vec<Entry>,
}

fn private_files(
    paths: &InstancePaths,
    summary: &inventory::Summary,
    host: &crate::server::InstanceRecord,
    overlaps_project: impl Fn(&Path) -> bool,
    deadline: Instant,
) -> Vec<Entry> {
    let mut files = Vec::new();
    // Optional evidence must leave time for the close record. Never persist payloads.
    let deadline = deadline.min(Instant::now() + Duration::from_secs(2));
    let mut budget = 12 * 1024 * 1024_u64;
    let mut capture = |path: PathBuf, valid: &dyn Fn(&[u8]) -> bool| -> Result<()> {
        if overlaps_project(&path) || budget == 0 || Instant::now() >= deadline {
            return Ok(());
        }
        let parent = path.parent().context("Missing file parent.")?;
        verify_directory_chain(&paths.root, parent)?;
        verify_metadata(&fs::symlink_metadata(parent)?, true, true)?;
        let mut entry = Entry::inspect(&path, false, deadline)?;
        if entry.directory || entry.bytes == 0 || entry.bytes > budget {
            return Ok(());
        }
        budget -= entry.bytes;
        let bytes = read_owned_optional(&path, entry.bytes, false)?.context("File moved.")?;
        if valid(&bytes) && Entry::inspect(&path, false, deadline)? == entry {
            entry.digest = Some(hash(&bytes));
            files.push(entry);
        }
        Ok(())
    };
    let _ = capture(paths.logs.join("agentpane.jsonl"), &|bytes| {
        let mut started = false;
        let Some(lines) = bytes.strip_suffix(b"\n") else {
            return false;
        };
        for line in lines.split(|byte| *byte == b'\n') {
            if Instant::now() >= deadline || line.len() > 64 * 1024 {
                return false;
            }
            let Ok(event) = serde_json::from_slice::<serde_json::Value>(line) else {
                return false;
            };
            if event["schema"] != 1
                || ![
                    "timestamp",
                    "severity",
                    "event_code",
                    "component",
                    "outcome",
                ]
                .iter()
                .all(|name| event[*name].is_string())
            {
                return false;
            }
            if event["event_code"] == "service.started" {
                if event["data_dir"].as_str() != paths.root.to_str()
                    || event["component"] != "server"
                    || !event["instance_id"].is_string()
                    || !event["boot_id"].is_string()
                    || !event["version"].is_string()
                    || !event["address"].is_string()
                    || event.as_object().map(|o| o.len()) != Some(11)
                {
                    return false;
                }
                if event["boot_id"] == host.boot_id {
                    if event["instance_id"] != host.instance_id || event["address"] != host.address
                    {
                        return false;
                    }
                    started = true;
                }
            } else if event.get("detail").is_none()
                || event.as_object().map(|o| o.len())
                    != Some(7 + usize::from(event["operation_id"].is_string()))
            {
                return false;
            }
        }
        started
    });
    for (id, epoch, digest) in &summary.exports {
        if uuid::Uuid::parse_str(id).is_ok() && uuid::Uuid::parse_str(epoch).is_ok() {
            let path = paths
                .artifacts
                .join("history-exports")
                .join(format!("{id}-{epoch}.txt"));
            let _ = capture(path, &|bytes| hash(bytes) == *digest);
        }
    }
    for (id, epoch) in &summary.sessions {
        if uuid::Uuid::parse_str(id).is_err() || uuid::Uuid::parse_str(epoch).is_err() {
            continue;
        }
        let _ = capture(paths.transcripts.join(format!("{id}.jsonl")), &|bytes| {
            let Some(lines) = bytes.strip_suffix(b"\n") else {
                return false;
            };
            lines.split(|byte| *byte == b'\n').all(|line| {
                Instant::now() < deadline
                    && serde_json::from_slice::<crate::domain::TranscriptFrame>(line).is_ok_and(
                        |frame| {
                            frame.epoch == *epoch
                                && frame.encoding == "base64"
                                && frame.sequence > 0
                                && !frame.gap
                                && chrono::DateTime::parse_from_rfc3339(&frame.captured_at).is_ok()
                                && base64::engine::general_purpose::STANDARD
                                    .decode(&frame.data)
                                    .is_ok()
                                && serde_json::to_vec(&frame).is_ok_and(|encoded| encoded == line)
                        },
                    )
            })
        });
    }
    files
}

pub(super) fn capture(
    home: &Path,
    paths: &InstancePaths,
    evidence: &Observation,
    host: &crate::server::InstanceRecord,
    deadline: Instant,
) -> Result<String> {
    let db = Database::inspect(paths, deadline);
    let summary = db.summary.as_ref().context("No compatible inventory.")?;
    ensure!(
        !summary.unresolved && !summary.parked && !summary.check_hold && !summary.external_hold,
        "Resolve pending work before deletion."
    );
    ensure!(
        evidence.verified_close()
            && db.schema.map(i64::from) == Some(crate::store::CURRENT_SCHEMA_VERSION)
            && db.schema == evidence.schema
            && db.seal == evidence.seal
            && db.identity == Some(evidence.database)
            && !summary.items.truncated
            && summary.project_roots.len() <= 256,
        "Ownership inventory is incomplete."
    );
    let overlaps_project = |path: &Path| {
        summary
            .project_roots
            .iter()
            .any(|root| !root.is_absolute() || root.starts_with(path) || path.starts_with(root))
    };
    ensure!(
        !overlaps_project(&paths.database)
            && !overlaps_project(&reset::journal_directory(home, paths)),
        "The database or saved requests overlap a registered project."
    );
    let registry = registry(home, paths)?;
    ensure!(
        registry.database.is_none_or(|d| d == evidence.database),
        "The database was replaced."
    );
    let mut items = Vec::new();
    for item in registry.items {
        ensure!(Instant::now() < deadline, "Ownership inventory timed out.");
        if overlaps_project(item.origin.path()) {
            continue;
        }
        if let Origin::Worktree {
            path,
            project,
            common,
            ..
        } = &item.origin
        {
            if !summary.managed.iter().any(|(p, original, repo)| {
                p == path && project == original && *repo == format!("git:{}", common.display())
            }) {
                continue;
            }
        }
        if item.origin.path().try_exists()? {
            items.push(item);
        }
    }
    let mut excluded = Vec::new();
    for entry in &summary.items.items {
        if let Some(path) = &entry.path {
            if !items.iter().any(|created| created.origin.path() == path) {
                excluded.push(path.clone());
            }
        }
    }
    let private = private_files(paths, summary, host, overlaps_project, deadline);
    let value = Ownership {
        version: u8::try_from(crate::store::CURRENT_SCHEMA_VERSION)?,
        delivery_clear: Some(crate::delivery::reconcile::require_settled(paths).is_ok()),
        evidence: evidence.clone(),
        inventory: hash(&serde_json::to_vec(summary)?),
        items,
        excluded,
        private,
    };
    ensure!(Instant::now() < deadline, "Ownership inventory timed out.");
    shutdown::save(
        home,
        &shutdown::record(home, paths, "ownership.json")?,
        &value,
    )?;
    Ok(hash(&serde_json::to_vec(&value)?))
}

pub(super) fn load(
    home: &Path,
    paths: &InstancePaths,
    evidence: &Observation,
) -> Result<Ownership> {
    let value: Ownership = shutdown::read(home, &shutdown::record(home, paths, "ownership.json")?)?
        .context("No complete ownership inventory. Keep this folder.")?;
    let mut expected = evidence.clone();
    let digest = expected.ownership_sha256.take();
    ensure!(
        evidence.verified_close()
            && digest == Some(hash(&serde_json::to_vec(&value)?))
            && matches!(
                (value.version, evidence.schema),
                (1, Some(1))
                    | (2, Some(2))
                    | (3, Some(3))
                    | (4, Some(4))
                    | (5, Some(5))
                    | (6, Some(6))
            )
            && value.evidence == expected
            && evidence.created
            && value.inventory.len() == 64,
        "The ownership inventory is stale. Keep this folder."
    );
    ensure!(
        value.delivery_clear == Some(true),
        "Cannot verify that checkout delivery is resolved. Keep this folder."
    );
    Ok(value)
}
