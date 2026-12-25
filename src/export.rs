use crate::config::{atomic_write_mode, InstancePaths};
use crate::diagnostics::{sanitize_value, DiagnosticSink};
use crate::store::Store;
use anyhow::{bail, Context, Result};
use chrono::Utc;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::ffi::{OsStr, OsString};
use std::fs::{self, Metadata};
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

pub fn export_sanitized(paths: &InstancePaths, output: &Path) -> Result<serde_json::Value> {
    crate::database::validate_live_database_family(paths)?;
    let destination = export_destination(&paths.database, output)?;
    let store = Store::open_current_readonly(&paths.database)?;
    let state = sanitize_state(serde_json::to_value(crate::workflow::state(&store)?)?);
    let events = DiagnosticSink::new(paths.logs.clone())?.read_sanitized(2_000)?;
    let diagnostics = sanitize_diagnostics(Value::Array(events));
    let manifest = serde_json::json!({
        "schema":1,
        "created_at":Utc::now().to_rfc3339(),
        "version":crate::VERSION,
        "format":"zip-store",
        "included":["manifest.json","state.json","diagnostics.json"],
        "excluded":["raw SQLite database","role/browser credentials","native provider histories","transcript payloads","repository source","raw hook and permission request payload bodies","permission command-family scope paths","runtime sockets"],
        "sanitization":"credential-shaped keys and plaintext authorization/cookie/password/secret/token/bearer values are redacted; user-authored freeform state, repository paths, provider launch arguments, permission inputs/access/scope previews, and command payloads are omitted; diagnostic details retain only selected correlation hashes and corrupt-record gap metadata",
        "limits":{"diagnostic_events":2000}
    });
    let entries = vec![
        ("manifest.json", serde_json::to_vec_pretty(&manifest)?),
        ("state.json", serde_json::to_vec_pretty(&state)?),
        ("diagnostics.json", serde_json::to_vec_pretty(&diagnostics)?),
    ];
    let archive = stored_zip(&entries)?;
    atomic_write_mode(&destination, &archive, Some(0o600))?;
    Ok(serde_json::json!({"output":output,"bytes":archive.len(),"manifest":manifest}))
}

fn export_destination(database: &Path, output: &Path) -> Result<PathBuf> {
    let database_parent = database
        .parent()
        .context("database has no parent directory")?;
    let database_directory = fs::metadata(database_parent)
        .with_context(|| format!("inspect database directory {}", database_parent.display()))?;
    let database_name = database.file_name().context("database has no file name")?;
    let protected_names = ["", "-wal", "-shm", "-journal"].map(|suffix| {
        let mut name = database_name.to_os_string();
        name.push(suffix);
        name
    });

    let name = output
        .file_name()
        .filter(|name| {
            output
                .as_os_str()
                .as_bytes()
                .rsplit(|byte| *byte == b'/')
                .next()
                == Some(name.as_bytes())
        })
        .context("diagnostics export output must name a file")?;
    let parent = output
        .parent()
        .context("diagnostics export output has no parent")?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let directory = resolve_export_directory(parent, &database_directory, &protected_names)?;
    let destination = directory.join(name);
    reject_export_database_name(&destination, name, &database_directory, &protected_names)?;

    // rename replaces the final directory entry, even when that entry is a symlink.
    if let Some(target) = export_entry_metadata(&destination)? {
        for name in &protected_names {
            if export_entry_metadata(&database_parent.join(name))?
                .is_some_and(|protected| same_file(&target, &protected))
            {
                bail!(
                    "diagnostics export cannot replace a live database file: {}",
                    output.display()
                );
            }
        }
    }
    Ok(destination)
}

fn resolve_export_directory(
    parent: &Path,
    database_directory: &Metadata,
    protected_names: &[OsString],
) -> Result<PathBuf> {
    match parent.canonicalize() {
        Ok(directory) => return Ok(directory),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("resolve export directory {}", parent.display()))
        }
    }

    // atomic_write can create missing parents. Resolve symlinks before processing ".."
    // and check each missing directory entry before it can occupy a sidecar name.
    let absolute = std::path::absolute(parent)?;
    let mut directory = PathBuf::from("/");
    for component in absolute.components() {
        match component {
            Component::Normal(name) => {
                let entry = directory.join(name);
                directory = match export_entry_metadata(&entry)? {
                    Some(_) => {
                        let resolved = entry.canonicalize().with_context(|| {
                            format!("resolve export directory {}", entry.display())
                        })?;
                        if !fs::metadata(&resolved)?.is_dir() {
                            bail!("export parent is not a directory: {}", entry.display());
                        }
                        resolved
                    }
                    None => {
                        reject_export_database_name(
                            &entry,
                            name,
                            database_directory,
                            protected_names,
                        )?;
                        entry
                    }
                };
            }
            Component::ParentDir => {
                directory.pop();
            }
            _ => {}
        }
    }
    Ok(directory)
}

fn reject_export_database_name(
    entry: &Path,
    name: &OsStr,
    database_directory: &Metadata,
    protected_names: &[OsString],
) -> Result<()> {
    // Reserve case variants even when a sidecar does not yet exist for an inode lookup.
    // An ASCII SQLite name also has Unicode case variants, such as S and long s.
    let unicode_uppercase = name
        .to_str()
        .filter(|name| !name.is_ascii())
        .map(str::to_uppercase);
    if protected_names.iter().any(|protected| {
        name.eq_ignore_ascii_case(protected)
            || unicode_uppercase
                .as_deref()
                .is_some_and(|upper| OsStr::new(upper).eq_ignore_ascii_case(protected))
    }) {
        let parent = entry.parent().context("export entry has no parent")?;
        match fs::metadata(parent) {
            Ok(directory) if same_file(&directory, database_directory) => {
                bail!(
                    "diagnostics export cannot replace a live database file: {}",
                    entry.display()
                );
            }
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect export directory {}", parent.display()))
            }
        }
    }
    Ok(())
}

fn export_entry_metadata(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error)
            .with_context(|| format!("inspect export or database entry {}", path.display())),
    }
}

fn same_file(left: &Metadata, right: &Metadata) -> bool {
    (left.dev(), left.ino()) == (right.dev(), right.ino())
}

// Only a previous projection carries this type. Deserialized JSON always
// enters through the raw path, even when an ID looks like an exported alias.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(transparent)]
struct Projected(Value);

impl std::ops::Deref for Projected {
    type Target = Value;

    fn deref(&self) -> &Value {
        &self.0
    }
}

type IdentifierProjection = fn(&Value, bool) -> Option<Value>;

trait ProjectionInput {
    fn into_parts(self) -> (Value, IdentifierProjection);
}

impl ProjectionInput for Value {
    fn into_parts(self) -> (Value, IdentifierProjection) {
        (self, export_identifier)
    }
}

impl ProjectionInput for Projected {
    fn into_parts(self) -> (Value, IdentifierProjection) {
        (self.0, |id, _| Some(id.clone()))
    }
}

// Log records can contain arbitrary JSON. Only export labels used by the
// corresponding emitter, even when an unknown label looks like a code.
fn diagnostic_labels(code: &str) -> Option<(&'static str, &'static [&'static str])> {
    Some(match code {
        "diagnostics.corrupt_record" => ("diagnostics", &["gap"]),
        "service.started" => ("server", &["success"]),
        "human.command.rejected" | "web.operation.rejected" => ("server", &["rejected"]),
        "control.ipc.rejected" => ("control", &["rejected"]),
        "role.ipc.rejected" => ("task_cli", &["rejected"]),
        "recovery.prior_boot" => ("recovery", &["attention_required"]),
        "recipe.intake" => ("recipe_schedule", &["deferred"]),
        "coordinator.tick" => ("coordinator", &["success", "deferred"]),
        "attention.observation" | "attention.episode_count" => {
            ("attention_observation", &["deferred"])
        }
        "backup.configuration" => ("database_backup", &["configured"]),
        "backup.started" => ("database_backup", &["started"]),
        "backup.finished" => (
            "database_backup",
            &[
                "unpublished",
                "verified",
                "publication_durability_unconfirmed",
                "retention_incomplete",
            ],
        ),
        "cmux.control.desired" => ("cmux", &["pending"]),
        "cmux.surface.unknown_discarded" => ("cmux", &["retired"]),
        "cmux.workspace.loss_classified" | "cmux.surface.loss_classified" => ("cmux", &["lost"]),
        "cmux.surface.created_and_focused" | "cmux.surface.focused" => ("cmux", &["ok"]),
        "cmux.history_pane" => (
            "cmux",
            &["reserved", "opened", "unknown", "failed", "closed"],
        ),
        "cmux.view" => (
            "cmux",
            &[
                "failed",
                "pending",
                "unknown_live",
                "unknown",
                "control",
                "blocked",
                "view_only",
                "recorded_output",
            ],
        ),
        _ => return None,
    })
}

fn sanitize_diagnostics(input: impl ProjectionInput) -> Projected {
    let (events, identifier) = input.into_parts();
    let Value::Array(events) = events else {
        return Projected(Value::Array(Vec::new()));
    };
    Projected(Value::Array(
        events
            .into_iter()
            .map(|event| {
                let mut exported = serde_json::Map::new();
                if let Some(schema) = event["schema"].as_u64() {
                    exported.insert("schema".into(), schema.into());
                }
                if let Some((component, outcomes)) =
                    event["event_code"].as_str().and_then(diagnostic_labels)
                {
                    exported.insert("event_code".into(), event["event_code"].clone());
                    if event["component"] == component {
                        exported.insert("component".into(), component.into());
                    }
                    if let Some(outcome) =
                        event["outcome"].as_str().filter(|s| outcomes.contains(s))
                    {
                        exported.insert("outcome".into(), outcome.into());
                    }
                }
                for key in ["timestamp", "severity", "operation_id"] {
                    let Some(value) = event.get(key) else {
                        continue;
                    };
                    let allowed = match key {
                        "timestamp" => timestamp(value),
                        "operation_id" => {
                            if let Some(id) = identifier(value, true) {
                                exported.insert(key.into(), id);
                            }
                            continue;
                        }
                        "severity" => {
                            matches!(value.as_str(), Some("info" | "warn" | "error" | "debug"))
                        }
                        _ => false,
                    };
                    if allowed {
                        exported.insert(key.to_owned(), value.clone());
                    }
                }
                let mut detail = serde_json::Map::new();
                for key in [
                    "candidate_hash",
                    "manifest_hash",
                    "configuration_hash",
                    "scope_hash",
                ] {
                    if valid_hash(&event["detail"][key]) {
                        detail.insert(key.to_owned(), event["detail"][key].clone());
                    }
                }
                if event["event_code"] == "diagnostics.corrupt_record" {
                    for key in ["byte_offset", "bytes"] {
                        if let Some(value) = event["detail"][key].as_u64() {
                            detail.insert(key.to_owned(), value.into());
                        }
                    }
                    if let Some(value) = event["detail"]["unterminated"].as_bool() {
                        detail.insert("unterminated".into(), value.into());
                    }
                }
                exported.insert("detail".into(), detail.into());
                sanitize_value(exported.into())
            })
            .collect(),
    ))
}

fn timestamp(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| s.len() <= 35 && chrono::DateTime::parse_from_rfc3339(s).is_ok())
}

const OMITTED: &str = "[OMITTED FROM SANITIZED EXPORT]";

fn valid_hash(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

// Main verification reuses the caller's operation ID as a control ID. Keep
// those references joinable even when the caller chose a UUID.
fn export_identifier(value: &Value, caller_controlled: bool) -> Option<Value> {
    let id = value.as_str()?;
    if id.is_empty() {
        return None;
    }
    if !caller_controlled
        && (id.len() > 128
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
            || sanitize_value(value.clone()) != *value)
    {
        return None;
    }
    let generated = uuid::Uuid::parse_str(id)
        .is_ok_and(|uuid| uuid.get_version_num() == 4 && uuid.to_string() == id)
        || id.strip_prefix("AP-").is_some_and(|suffix| {
            suffix.len() == 8 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
        });
    if !caller_controlled && generated {
        return Some(value.clone());
    }
    let digest = Sha256::digest(id.as_bytes());
    Some(format!("anon:{}", hex::encode(&digest[..16])).into())
}

fn sanitize_state(input: impl ProjectionInput) -> Projected {
    let (value, identifier) = input.into_parts();
    Projected(project("state", &value, identifier))
}

// Each edge names a DTO position. Never descend into an object just because
// one of its members has a familiar name.
fn scalar_fields(context: &str) -> &'static [&'static str] {
    match context {
        "state" => &["schema", "revision", "generated_at"],
        "projects" => &["id", "version", "queue_paused"],
        "trip" => &["active_config_revision_id", "manifest_hash"],
        "detected" => &[
            "kind",
            "customized",
            "observation_hash",
            "configuration",
            "configuration_error",
        ],
        "configuration" => &["id", "revision", "configuration_hash", "state"],
        "tasks" => &["id", "project_id", "version", "archived", "lifecycle"],
        "dependencies" => &["task_id"],
        "active_attempt" => &[
            "id",
            "parent_attempt_id",
            "status",
            "candidate_hash",
            "plan_hash",
        ],
        "workflow" => &[
            "selection_revision",
            "execution_config_revision_id",
            "profile_revision_id",
        ],
        "checkout_scope" => &[
            "task_id",
            "project_id",
            "scope_hash",
            "configuration_hash",
            "selection_hash",
            "writer_policy_hash",
        ],
        "run" => &["attempt_id", "parent_attempt_id", "integration_recorded"],
        "result" => &[
            "id",
            "state",
            "snapshot_id",
            "candidate_hash",
            "selected_check_revision",
        ],
        "manifests" => &[
            "id",
            "block_hash",
            "availability",
            "selected_count",
            "included_count",
            "omitted_count",
        ],
        "selection_items" => &["entry_id", "revision_id", "expected_entry_version"],
        "profile_sets" => &[
            "id",
            "project_id",
            "revision_id",
            "configuration_hash",
            "roles",
        ],
        "task_recipes" => &["id", "project_id", "revision_id", "configuration_hash"],
        "recipe_schedules" => &[
            "id",
            "project_id",
            "recipe_revision_id",
            "paused",
            "version",
        ],
        "execution_grant" => &["id", "state"],
        "fire" => &[
            "id",
            "task_id",
            "attempt_id",
            "outcome",
            "allowance_reserved",
            "invocations_spent",
            "missed_count",
        ],
        "stop_binding" => &[
            "occurrence_id",
            "attempt_id",
            "session_id",
            "role_generation_id",
        ],
        "stop_intent" => &["schedule_id", "occurrence_id", "expected_version"],
        "stop_targets" => &["attempt_id", "check_run_id", "status"],
        "capabilities" => &["id", "provider", "config_hash", "status"],
        "active_sessions" => &[
            "id",
            "attempt_id",
            "role_generation_id",
            "provider",
            "status",
            "exit_code",
        ],
        "cmux_surface" => &["id", "surface_state", "binding_revision"],
        "failure" => &["hook_event_id"],
        "controls" | "guidance" | "switches" => &["id", "attempt_id", "state"],
        "check_suites" => &["id", "project_id", "version"],
        "checks" => &[
            "id",
            "attempt_id",
            "check_id",
            "candidate_hash",
            "failure_category",
            "status",
            "exit_code",
            "elapsed_millis",
        ],
        "recovery" => &["id", "attempt_id", "state", "retry_prerequisite"],
        "binding" => &[
            "recovery_id",
            "attempt_id",
            "retry_enabled",
            "retry_prerequisite",
        ],
        "target" => &["project_id", "task_id", "attempt_id", "session_id"],
        "trip_setups" => &[
            "setup_operation_id",
            "project_id",
            "state",
            "proposal_hash",
            "selected_profiles_hash",
            "approved_preimages_hash",
        ],
        "target_inventory" => &["head"],
        "final_files" => &["source_sha256", "preimage_sha256"],
        "sessions" => &["id", "attempt_id", "status"],
        "probe_receipts" => &["id", "profile_hash", "generation_id", "result"],
        "manager_control" => &["current", "requested", "quiescent"],
        "hold" => &["id", "state", "signal_delivery_state"],
        "selected_profiles" => &["profile_hash", "state"],
        "probes" => &[
            "profile_hash",
            "state",
            "project_configuration_hash",
            "adapter_hash",
            "capability_key",
            "failure_category",
        ],
        "runtime_admissions" => &["id", "state", "scope_hash", "fresh_call_count"],
        "trip_explorer" => &["id", "attempt_id", "activated", "candidate_hash"],
        "trip_lanes" => &["id", "attempt_id", "state", "frozen_seams_hash"],
        "integration_request" => &["id", "state", "requested_by_generation_id"],
        "trip_checks" => &["id", "project_id", "config_revision_id", "timeout_seconds"],
        "trip_task_verification" => &[
            "attempt_id",
            "check_id",
            "selected_revision",
            "exact_command_hash",
            "scope_hash",
        ],
        "proofs" => &["provider", "account_identity", "expired"],
        "workflow_execution" => &["project_id", "trip_ready", "single_agent_ready"],
        "configurations" => &["id", "revision", "content_hash"],
        "execution_checks" => &["id", "timeout_seconds"],
        "guidance_files" => &["sha256", "bytes"],
        _ => &[],
    }
}

fn project(context: &str, input: &Value, identifier: IdentifierProjection) -> Value {
    let mut output = serde_json::Map::new();
    for &key in scalar_fields(context) {
        let Some(value) = input.get(key) else {
            continue;
        };
        let keep = match key {
            "configuration"
            | "configuration_error"
            | "roles"
            | "retry_prerequisite"
            | "current"
            | "requested"
            | "account_identity" => {
                output.insert(key.into(), OMITTED.into());
                continue;
            }
            key if key == "id" || key.ends_with("_id") => {
                let control = key == "id" && matches!(context, "controls" | "hold");
                if let Some(id) = identifier(value, control) {
                    output.insert(key.into(), id);
                }
                continue;
            }
            "sha256" | "source_sha256" | "preimage_sha256" | "capability_key" => valid_hash(value),
            key if key.ends_with("_hash") => valid_hash(value),
            "head" => value.as_str().is_some_and(|head| {
                matches!(head.len(), 40 | 64) && head.bytes().all(|b| b.is_ascii_hexdigit())
            }),
            "availability" => value == "Frozen and available in context",
            "result" => matches!(value.as_str(), Some("success" | "failed")),
            "failure_category" if context == "checks" => value == "launch_failed",
            "failure_category" => matches!(
                value.as_str(),
                Some(
                    "os_denial"
                        | "provider_denial"
                        | "shell_construction"
                        | "model_refusal"
                        | "observation_unavailable"
                        | "unexpected_result"
                        | "authentication_missing"
                )
            ),
            "generated_at" => timestamp(value),
            "revision" if context == "state" => value
                .as_str()
                .is_some_and(|s| s.parse::<u64>().is_ok_and(|number| number.to_string() == s)),
            "provider" => matches!(value.as_str(), Some("codex" | "claude" | "agy")),
            "kind" => matches!(
                value.as_str(),
                Some(
                    "partial"
                        | "invalid"
                        | "compatible"
                        | "customized"
                        | "alternate_root"
                        | "absent"
                        | "incompatible"
                )
            ),
            "state" if context == "execution_grant" => matches!(
                value.as_str(),
                Some("recorded" | "revoked" | "restore_invalidated")
            ),
            "state"
            | "status"
            | "surface_state"
            | "signal_delivery_state"
            | "lifecycle"
            | "outcome" => matches!(
                value.as_str(),
                Some(
                    "backlog"
                        | "ready"
                        | "in_progress"
                        | "done"
                        | "pending"
                        | "queued"
                        | "running"
                        | "held"
                        | "blocked"
                        | "paused"
                        | "needs_input"
                        | "exited"
                        | "finished"
                        | "interrupted"
                        | "launch_failed"
                        | "failed"
                        | "cancelled"
                        | "completed"
                        | "supported"
                        | "unsupported"
                        | "unverified"
                        | "unknown"
                        | "prepared"
                        | "activated"
                        | "yielded"
                        | "requested"
                        | "dispatched"
                        | "superseded"
                        | "accepted"
                        | "recorded"
                        | "restore_invalidated"
                        | "revoked"
                        | "quiescent"
                        | "recovery_required"
                        | "attention_required"
                        | "resolved"
                        | "reserved"
                        | "stop_requested"
                        | "skipped"
                        | "missed"
                        | "started"
                        | "succeeded"
                        | "created"
                )
            ),
            "exit_code" => value.as_i64().is_some_and(|n| i32::try_from(n).is_ok()),
            "allowance_reserved" => value.is_boolean() || matches!(value.as_u64(), Some(0 | 1)),
            "queue_paused"
            | "customized"
            | "archived"
            | "integration_recorded"
            | "paused"
            | "retry_enabled"
            | "quiescent"
            | "activated"
            | "expired"
            | "trip_ready"
            | "single_agent_ready" => value.is_boolean(),
            _ => value.is_u64(),
        };
        if keep {
            output.insert(key.into(), value.clone());
        }
    }

    let objects: &[(&str, &str)] = match context {
        "state" => &[("provider_validation", "provider_validation")],
        "projects" => &[("trip", "trip")],
        "trip" => &[("detected", "detected"), ("configuration", "configuration")],
        "tasks" => &[
            ("active_attempt", "active_attempt"),
            ("workflow", "workflow"),
            ("knowledge", "knowledge"),
        ],
        "workflow" => &[("run", "run"), ("checkout_scope", "checkout_scope")],
        "run" => &[("result", "result")],
        "knowledge" => &[
            ("selection", "confirmation"),
            ("preparation", "preparation"),
        ],
        "preparation" => &[("confirmation", "confirmation")],
        "confirmation" => &[("request", "request")],
        "recipe_schedules" => &[("last_fire", "fire")],
        "fire" => &[
            ("stop_binding", "stop_binding"),
            ("stop_intent", "stop_intent"),
        ],
        "active_sessions" => &[
            ("cmux_surface", "cmux_surface"),
            ("native_turn", "native_turn"),
        ],
        "native_turn" => &[("failure", "failure")],
        "attention" => &[("target", "target")],
        "continuation_actions" => &[("binding", "binding")],
        "trip_setups" => &[
            ("manager_control", "manager_control"),
            ("target_inventory", "target_inventory"),
        ],
        "target_inventory" => &[("trip_installation", "trip_installation")],
        "manager_control" => &[("hold", "hold")],
        "trip_lanes" => &[("integration_request", "integration_request")],
        "configurations" => &[("configuration", "execution_configuration")],
        _ => &[],
    };
    for &(key, child) in objects {
        if input[key].is_object() {
            output.insert(key.into(), project(child, &input[key], identifier));
        }
    }
    let arrays: &[&str] = match context {
        "state" => &[
            "projects",
            "tasks",
            "profile_sets",
            "task_recipes",
            "recipe_schedules",
            "capabilities",
            "active_sessions",
            "controls",
            "guidance",
            "check_suites",
            "checks",
            "switches",
            "recovery",
            "trip_setups",
            "trip_explorer",
            "trip_lanes",
            "trip_checks",
            "trip_task_verification",
            "continuation_actions",
            "attention",
            "workflow_execution",
        ],
        "tasks" => &["dependencies"],
        "knowledge" => &["manifests"],
        "request" => &["selection"],
        "recipe_schedules" => &["occurrences"],
        "fire" => &["stop_targets"],
        "trip_setups" => &[
            "selected_profiles",
            "runtime_admissions",
            "sessions",
            "probe_receipts",
            "final_files",
        ],
        "runtime_admissions" => &["probes"],
        "provider_validation" => &["proofs"],
        "workflow_execution" => &["configurations"],
        "configurations" => &["checks"],
        "execution_configuration" => &["guidance"],
        _ => &[],
    };
    for &key in arrays {
        if let Some(rows) = input[key].as_array() {
            let child = match (context, key) {
                ("request", "selection") => "selection_items",
                ("recipe_schedules", "occurrences") => "fire",
                ("configurations", "checks") => "execution_checks",
                ("execution_configuration", "guidance") => "guidance_files",
                _ => key,
            };
            let rows = rows
                .iter()
                .filter(|row| row.is_object())
                .map(|row| project(child, row, identifier));
            output.insert(key.into(), Value::Array(rows.collect()));
        }
    }
    match context {
        "recipe_schedules" | "fire" | "stop_binding" | "stop_intent" => {
            let (original, alias) = if context != "recipe_schedules" {
                ("authorization_id", "grant_id")
            } else {
                ("active_authorization_id", "active_grant_id")
            };
            if let Some(id) = input.get(original).or_else(|| input.get(alias)) {
                if id.is_null() {
                    output.insert(alias.into(), Value::Null);
                } else if let Some(id) = identifier(id, false) {
                    output.insert(alias.into(), id);
                }
            }
            if context == "recipe_schedules" {
                let grant = &input["authorization"];
                if grant.is_object() {
                    let state = if !grant["restore_invalidated_at"].is_null() {
                        "restore_invalidated"
                    } else if !grant["revoked_at"].is_null() {
                        "revoked"
                    } else {
                        "recorded"
                    };
                    let mut exported = project("execution_grant", grant, identifier);
                    exported["state"] = state.into();
                    output.insert("execution_grant".into(), exported);
                } else if input["execution_grant"].is_object() {
                    output.insert(
                        "execution_grant".into(),
                        project("execution_grant", &input["execution_grant"], identifier),
                    );
                }
            }
        }
        "capabilities" if input.get("proof").is_some() => {
            let hash = &input["proof"]["runtime_scope"]["scope_hash"];
            let proof = if valid_hash(hash) {
                serde_json::json!({"runtime_scope":{"scope_hash":hash}})
            } else {
                OMITTED.into()
            };
            output.insert("proof".into(), proof);
        }
        "detected" | "trip_installation" => {
            // File names are private. Accept the projected array on a second pass.
            let hashes = match &input["hashes"] {
                Value::Object(map) => map.values().filter(|v| valid_hash(v)).cloned().collect(),
                Value::Array(rows) => rows.iter().filter(|v| valid_hash(v)).cloned().collect(),
                _ => return output.into(),
            };
            output.insert("hashes".into(), Value::Array(hashes));
        }
        "trip_checks" | "result" | "execution_checks" if input.get("acceptance_rows").is_some() => {
            let rows = match input["acceptance_rows"].as_array() {
                Some(rows) => Value::Array(
                    rows.iter()
                        .map(|row| match row["status"].as_str() {
                            Some(status @ ("met" | "unmet")) => {
                                serde_json::json!({"status":status})
                            }
                            _ => OMITTED.into(),
                        })
                        .collect(),
                ),
                None => OMITTED.into(),
            };
            output.insert("acceptance_rows".into(), rows);
        }
        _ => {}
    }
    output.into()
}

pub fn offline_logs(paths: &InstancePaths, lines: usize) -> Result<Vec<serde_json::Value>> {
    DiagnosticSink::new(paths.logs.clone())?.read_sanitized(lines)
}

fn stored_zip(entries: &[(&str, Vec<u8>)]) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        if name.len() > u16::MAX as usize
            || data.len() > u32::MAX as usize
            || output.len() > u32::MAX as usize
        {
            bail!("sanitized export exceeds ZIP32 limits")
        }
        let offset = output.len() as u32;
        let crc = crc32(data);
        push_u32(&mut output, 0x04034b50);
        push_u16(&mut output, 20);
        push_u16(&mut output, 0);
        push_u16(&mut output, 0);
        push_u16(&mut output, 0);
        push_u16(&mut output, 0x21);
        push_u32(&mut output, crc);
        push_u32(&mut output, data.len() as u32);
        push_u32(&mut output, data.len() as u32);
        push_u16(&mut output, name.len() as u16);
        push_u16(&mut output, 0);
        output.extend_from_slice(name.as_bytes());
        output.extend_from_slice(data);

        push_u32(&mut central, 0x02014b50);
        push_u16(&mut central, 20);
        push_u16(&mut central, 20);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0x21);
        push_u32(&mut central, crc);
        push_u32(&mut central, data.len() as u32);
        push_u32(&mut central, data.len() as u32);
        push_u16(&mut central, name.len() as u16);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u32(&mut central, 0);
        push_u32(&mut central, offset);
        central.extend_from_slice(name.as_bytes());
    }
    let central_offset = output.len() as u32;
    let central_size = central.len() as u32;
    output.extend_from_slice(&central);
    push_u32(&mut output, 0x06054b50);
    push_u16(&mut output, 0);
    push_u16(&mut output, 0);
    push_u16(&mut output, entries.len() as u16);
    push_u16(&mut output, entries.len() as u16);
    push_u32(&mut output, central_size);
    push_u32(&mut output, central_offset);
    push_u16(&mut output, 0);
    Ok(output)
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320_u32 & (0_u32.wrapping_sub(crc & 1)));
        }
    }
    !crc
}

fn push_u16(output: &mut Vec<u8>, value: u16) {
    output.extend_from_slice(&value.to_le_bytes());
}
fn push_u32(output: &mut Vec<u8>, value: u32) {
    output.extend_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use rusqlite::params;
    use std::os::unix::fs::symlink;

    fn fixture_alias(id: &str) -> String {
        format!("anon:{:.32}", hex::encode(Sha256::digest(id.as_bytes())))
    }

    async fn diagnostics_export_cli(paths: &InstancePaths, output: &Path) -> Result<()> {
        let cli = crate::cli::Cli::try_parse_from([
            OsStr::new("agentpane"),
            OsStr::new("diagnostics"),
            OsStr::new("export"),
            OsStr::new("--data-dir"),
            paths.root.as_os_str(),
            OsStr::new("--output"),
            output.as_os_str(),
        ])?;
        crate::cli::run(cli).await
    }

    fn assert_valid_diagnostics_zip(archive: &Path) {
        let check = std::process::Command::new("unzip")
            .arg("-t")
            .arg(archive)
            .output()
            .unwrap();
        assert!(
            check.status.success(),
            "invalid diagnostics ZIP: {} {}",
            String::from_utf8_lossy(&check.stdout),
            String::from_utf8_lossy(&check.stderr)
        );
    }

    #[test]
    fn schedule_authorization_export_keeps_identity_without_executable_scope() {
        for schema in [1, 2] {
            let occurrence = serde_json::json!({
                "id":"occurrence-safe","authorization_id":"grant-safe","outcome":"recovery_required",
                "attempt_id":"root-safe","invocations_spent":3,"allowance_reserved":1,
                "stop_binding":{"occurrence_id":"occurrence-safe","authorization_id":"grant-safe",
                    "attempt_id":"child-safe","session_id":"session-safe",
                    "process":{"native_start_marker":"PRIVATE-PROCESS"}},
                "stop_process_identity_json":{"arbitrary":"PRIVATE-PROCESS"},
                "stop_targets":[{"attempt_id":"child-safe","status":"quiescent",
                    "process_identity_json":"PRIVATE-TARGET"}]
            });
            let authorization = serde_json::json!({"id":"grant-safe","scope":{
                "schema":schema,"preset":"build_and_review",
                "repository_identity":"PRIVATE-REPOSITORY","knowledge":{"arbitrary":"PRIVATE-KNOWLEDGE"},
                "writer_admission":{"capability_key":"PRIVATE-WRITER"},
                "reviewer_admission":{"capability_key":"PRIVATE-REVIEWER"}},
                "scope_json":"PRIVATE-SERIALIZED-SCOPE"});
            let check = serde_json::json!({"id":"check-safe","attempt_id":"child-safe","status":"interrupted",
                "evidence":{"schedule_stop_target":{"anchor":"PRIVATE-ANCHOR","targets":["PRIVATE-TARGET"]}},
                "schedule_stop_target":{"occurrence_id":"occurrence-safe","authorization_id":"grant-safe",
                    "attempt_id":"child-safe","check_run_id":"check-safe",
                    "anchor":{"native_start_marker":"PRIVATE-ANCHOR"},"targets":[{"pid":"PRIVATE-PID"}]}});
            let state = sanitize_state(serde_json::json!({
                "recipe_schedules":[{"id":"schedule-safe","active_authorization_id":"grant-safe",
                    "authorization":authorization,"occurrences":[occurrence],"last_fire":occurrence}],
                "tasks":[{"id":"task-safe","active_attempt":{"id":"child-safe","parent_attempt_id":"root-safe",
                    "schedule_occurrence":occurrence,"authorization":authorization}}],
                "checks":[check],
                "operation_receipts":[{"operation_id":"operation-safe","result":{"occurrence":occurrence,"check":check,"authorization":authorization}}],
                "projections":[{"nested":{"occurrence":occurrence,"check":check,"authorization":authorization}}]
            }));
            let serialized = state.to_string();
            assert!(!serialized.contains("PRIVATE-"), "{serialized}");
            for retained in [
                "schedule-safe",
                "grant-safe",
                "occurrence-safe",
                "root-safe",
                "child-safe",
                "check-safe",
            ] {
                assert!(
                    serialized.contains(&fixture_alias(retained)),
                    "omitted {retained}"
                );
                assert!(!serialized.contains(retained));
            }
            assert!(serialized.contains("recovery_required"));
            assert!(serialized.contains("quiescent"));
            assert_eq!(
                state["recipe_schedules"][0]["occurrences"][0]["invocations_spent"],
                3
            );
            assert_eq!(
                state["tasks"][0]["active_attempt"]["parent_attempt_id"],
                fixture_alias("root-safe")
            );
            let schedule = &state["recipe_schedules"][0];
            let grant = fixture_alias("grant-safe");
            assert_eq!(schedule["active_grant_id"], grant);
            assert_eq!(schedule["execution_grant"]["state"], "recorded");
            assert_eq!(schedule["execution_grant"]["id"], grant);
            assert_eq!(
                schedule["occurrences"][0]["stop_binding"]["session_id"],
                fixture_alias("session-safe")
            );
            assert_eq!(schedule["last_fire"]["grant_id"], grant);
            assert_eq!(schedule["occurrences"][0]["grant_id"], grant);
            assert_eq!(sanitize_state(state.clone()), state);
        }
    }

    #[test]
    fn sanitized_exports_omit_provider_account_identity() {
        let data = serde_json::json!({
            "provider": "codex",
            "account_identity": "private@example.invalid",
            "nested": [{"account_identity": "another identity", "status": "signed_in"}]
        });
        let state = sanitize_state(serde_json::json!({
            "provider_validation":{"proofs":[data,{"account_identity":"another identity","expired":true}]}
        }));
        assert_eq!(
            state["provider_validation"]["proofs"],
            serde_json::json!([
                {"provider":"codex","account_identity":OMITTED},
                {"expired":true,"account_identity":OMITTED}
            ])
        );
        let events = sanitize_diagnostics(serde_json::json!([{
            "event_code":"role.ipc.rejected","account_identity":data["account_identity"],"detail":data
        }]));
        assert_eq!(
            events.0,
            serde_json::json!([{"event_code":"role.ipc.rejected","detail":{}}])
        );
        assert_eq!(sanitize_diagnostics(events.clone()), events);
        for exported in [state, events] {
            let serialized = serde_json::to_string(&exported).unwrap();
            assert!(!serialized.contains("private@example.invalid"));
            assert!(!serialized.contains("another identity"));
        }
    }

    #[test]
    fn knowledge_freeform_is_omitted_at_every_nested_export_position() {
        let private = serde_json::json!({
            "entry_id":"retained-entry", "revision_id":"retained-revision", "state":"needs_revalidation",
            "content_hash":"retained-hash", "statement":"PRIVATE-KNOWLEDGE-STATEMENT",
            "sources":[{"identity_hash":"retained-source-hash", "text":"PRIVATE-SOURCE-TEXT", "excerpt":"PRIVATE-SOURCE-EXCERPT"}],
            "preview":{"block":"PRIVATE-FROZEN-BLOCK", "warning":"PRIVATE-WARNING"},
            "assembled_input":"PRIVATE-ASSEMBLED-INPUT", "user_text":"PRIVATE-USER-TEXT",
            "preview_user_text":"PRIVATE-PREVIEW-TEXT", "category":"PRIVATE-CATEGORY",
            "tags":["PRIVATE-TAG"], "author":"PRIVATE-AUTHOR"
        });
        let state = sanitize_state(serde_json::json!({
            "knowledge":private,
            "tasks":[{"id":"retained-task", "knowledge":{
                "selection":{"request":{"selection":[private],"user_text":"PRIVATE-USER-TEXT"}},
                "preparation":{"confirmation":{"request":{"selection":[private]}}},
                "manifests":[{"id":"retained-manifest","block_hash":"b".repeat(64),"preview":private}]
            }}],
            "operation_receipts":[{"operation_id":"retained-operation", "result":private}],
            "projections":[{"nested":private}]
        }));
        let serialized = serde_json::to_string(&state).unwrap();
        assert!(!serialized.contains("PRIVATE-"), "{serialized}");
        for retained in [
            "retained-entry",
            "retained-revision",
            "retained-manifest",
            "retained-task",
        ] {
            assert!(
                serialized.contains(&fixture_alias(retained)),
                "omitted {retained}"
            );
            assert!(!serialized.contains(retained));
        }
        assert!(serialized.contains(&"b".repeat(64)));
    }

    #[test]
    fn projection_rejects_malformed_fields_and_discards_dynamic_keys() {
        let hash = "a".repeat(64);
        let operation = uuid::Uuid::new_v4().to_string();
        let state = sanitize_state(serde_json::json!({
            "projects":[{"trip":{"detected":{"hashes":{
                "PRIVATE-PATH":hash,"other":"PRIVATE-HASH","future":{"id":"PRIVATE-NESTED"}
            }}}}],
            "tasks":[{"id":"/PRIVATE-ID","version":{"id":"PRIVATE-VERSION"},
                "lifecycle":"PRIVATE-STATUS","future":{"id":"PRIVATE-ID"},
                "knowledge":{"manifests":[{"availability":"PRIVATE-AVAILABILITY"}]}},
                {"id":"AP-1234ABCD"}],
            "controls":[{"id":operation}],
            "trip_setups":[{
                "manager_control":{"hold":{"id":operation}},
                "target_inventory":{"head":"PRIVATE-HEAD","trip_installation":{
                    "hashes":{"PRIVATE-KEY":hash,"unexpected":"PRIVATE-INVALID"}
                }},
                "final_files":[{"source_sha256":"PRIVATE-SOURCE","preimage_sha256":false}],
                "sessions":[{"id":"setup-session","launch_error":"PRIVATE-ERROR"}],
                "probe_receipts":[{"result":"PRIVATE-RESULT","profile_hash":hash}],
                "runtime_admissions":[{"probes":[{
                    "failure_category":"PRIVATE-FAILURE","capability_key":"PRIVATE-KEY"
                }]}]
            }],
            "trip_task_verification":[{"exact_command_hash":"PRIVATE-COMMAND","scope_hash":42}],
            "trip_checks":[{"acceptance_rows":[null,42,{"status":"met","id":"PRIVATE-ROW"}]},
                {"acceptance_rows":{"status":"PRIVATE-STATUS"}}],
            "checks":[{"candidate_hash":"PRIVATE-HASH","exit_code":"PRIVATE-EXIT",
                "failure_category":"PRIVATE-FAILURE"}]
        }));
        assert_eq!(
            state["trip_setups"][0]["target_inventory"]["trip_installation"]["hashes"],
            serde_json::json!([hash])
        );
        assert_eq!(
            state["trip_setups"][0]["sessions"][0]["id"],
            fixture_alias("setup-session")
        );
        assert_eq!(
            state["trip_setups"][0]["probe_receipts"][0],
            serde_json::json!({"profile_hash":hash})
        );
        assert_eq!(state["trip_task_verification"][0], serde_json::json!({}));
        assert_eq!(
            state["projects"][0]["trip"]["detected"]["hashes"],
            serde_json::json!([hash])
        );
        assert_eq!(
            state["trip_checks"][0]["acceptance_rows"],
            serde_json::json!([OMITTED, OMITTED, {"status":"met"}])
        );
        assert_eq!(state["trip_checks"][1]["acceptance_rows"], OMITTED);
        assert_eq!(state["tasks"][1]["id"], "AP-1234ABCD");
        let alias = fixture_alias(&operation);
        assert_eq!(state["controls"][0]["id"], alias);
        assert_eq!(
            state["trip_setups"][0]["manager_control"]["hold"]["id"],
            alias
        );
        let events = sanitize_diagnostics(serde_json::json!([{"operation_id":operation}]));
        assert_eq!(events[0]["operation_id"], alias);
        assert_eq!(sanitize_diagnostics(events.clone()), events);
        let raw = serde_json::to_value(&events).unwrap();
        assert_eq!(
            sanitize_diagnostics(raw)[0]["operation_id"],
            fixture_alias(&alias)
        );
        assert!(!state.to_string().contains("PRIVATE-"));
        assert_eq!(sanitize_state(state.clone()), state);
    }

    #[test]
    fn capability_proof_retains_only_a_valid_runtime_scope_hash() {
        let valid_hash = hex::encode(Sha256::digest(b"published runtime scope"));
        for (hash, retained) in [
            (serde_json::json!(valid_hash), true),
            (serde_json::json!("a".repeat(63)), false),
            (serde_json::json!("z".repeat(64)), false),
            (serde_json::json!("/private/PRIVATE-SCOPE-PATH"), false),
            (
                serde_json::json!({"extension":"PRIVATE-SCOPE-EXTENSION"}),
                false,
            ),
            (serde_json::Value::Null, false),
        ] {
            let proof = serde_json::json!({
                "runtime_scope":{
                    "scope_hash":hash,
                    "fixture_repository_identity":"PRIVATE-FIXTURE-IDENTITY",
                    "extension":{"arbitrary":"PRIVATE-SCOPE-EXTENSION"}
                },
                "extension":"PRIVATE-PROOF-EXTENSION"
            });
            let sanitized = sanitize_state(serde_json::json!({
                "capabilities":[{"id":"capability-id","status":"supported","proof":proof}],
                "unrelated":{"proof":proof}
            }));
            assert_eq!(
                sanitized["capabilities"][0]["id"],
                fixture_alias("capability-id")
            );
            assert_eq!(sanitized["capabilities"][0]["status"], "supported");
            assert!(sanitized.get("unrelated").is_none());
            if retained {
                assert_eq!(
                    sanitized["capabilities"][0]["proof"],
                    serde_json::json!({"runtime_scope":{"scope_hash":valid_hash}})
                );
            } else {
                assert_eq!(
                    sanitized["capabilities"][0]["proof"],
                    "[OMITTED FROM SANITIZED EXPORT]"
                );
            }
            assert!(!sanitized.to_string().contains("PRIVATE-"));
            assert_eq!(sanitize_state(sanitized.clone()), sanitized);
        }
    }

    #[test]
    fn public_export_omits_inspected_configuration_and_path_errors() {
        let root = std::env::temp_dir().join(format!(
            "agentpane-export-inspection-{}",
            uuid::Uuid::new_v4()
        ));
        let repository = root.join("PRIVATE-INSPECTION-ROOT");
        std::fs::create_dir_all(&repository).unwrap();
        let git = |path: &Path, arguments: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(path)
                .args(arguments)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&repository, &["init", "-q"]);
        for key in ["user.name", "user.email"] {
            let configured = git(Path::new(env!("CARGO_MANIFEST_DIR")), &["config", key]);
            git(&repository, &["config", key, &configured]);
        }
        git(
            &repository,
            &[
                "commit",
                "--allow-empty",
                "-qm",
                "Create export inspection fixture",
            ],
        );
        assert_eq!(
            git(&repository, &["log", "-1", "--format=%B"]),
            "Create export inspection fixture"
        );
        let repository = repository.canonicalize().unwrap();
        let installation = repository.join(".agents/trip-explorer");
        std::fs::create_dir_all(&installation).unwrap();
        let configuration = serde_json::json!({
            "project_name":"PRIVATE-INSPECTED-PROJECT",
            "guidance":["docs/PRIVATE-INSPECTED-GUIDANCE.md"],
            "documentation":{"no_change_text":"PRIVATE-INSPECTED-POLICY"},
            "extension":{"private_location":"/Users/person/PRIVATE-INSPECTED-EXTENSION"}
        });
        let config_path = installation.join("config.json");
        let adapters_path = installation.join("adapters.json");
        std::fs::write(&config_path, configuration.to_string()).unwrap();
        std::fs::write(&adapters_path, b"{}").unwrap();

        let paths = InstancePaths::resolve(Some(root.join("instance"))).unwrap();
        std::fs::create_dir_all(&paths.state).unwrap();
        let store = Store::open(&paths.database).unwrap();
        let project = crate::workflow::execute(
            &store,
            &crate::domain::HumanCommand::AddProject {
                operation_id: "register-export-inspection-project".into(),
                path: repository.clone(),
                display_name: "PRIVATE-INSPECTED-PROJECT".into(),
            },
        )
        .unwrap()
        .entity_id;
        for omitted_field in ["configuration", "configuration_error"] {
            if omitted_field == "configuration_error" {
                std::fs::remove_file(&config_path).unwrap();
                std::os::unix::fs::symlink(&adapters_path, &config_path).unwrap();
            }
            let inspected = crate::trip::inspect_registered_project(&store, &project).unwrap();
            let projected = serde_json::to_value(crate::workflow::state(&store).unwrap()).unwrap();
            let detected = &projected["projects"][0]["trip"]["detected"];
            assert_eq!(detected, &inspected["observation"]);
            if omitted_field == "configuration" {
                assert_eq!(detected[omitted_field], configuration);
            } else {
                assert!(detected[omitted_field]
                    .as_str()
                    .unwrap()
                    .contains(repository.to_str().unwrap()));
            }
            let sanitized = sanitize_state(projected.clone());
            let exported_observation = &sanitized["projects"][0]["trip"]["detected"];
            assert_eq!(
                exported_observation[omitted_field],
                "[OMITTED FROM SANITIZED EXPORT]"
            );
            assert_eq!(exported_observation["kind"], "partial");
            assert_eq!(exported_observation["customized"], false);
            assert_eq!(
                exported_observation["observation_hash"],
                detected["observation_hash"]
            );
            assert_eq!(sanitized["projects"][0]["id"], project);

            let archive = root.join(format!("{omitted_field}.zip"));
            export_sanitized(&paths, &archive).unwrap();
            let bytes = std::fs::read(archive).unwrap();
            let exported = String::from_utf8_lossy(&bytes);
            for private in [
                "PRIVATE-INSPECTION-ROOT",
                "PRIVATE-INSPECTED-PROJECT",
                "PRIVATE-INSPECTED-GUIDANCE",
                "PRIVATE-INSPECTED-POLICY",
                "PRIVATE-INSPECTED-EXTENSION",
            ] {
                assert!(
                    !exported.contains(private),
                    "{omitted_field} leaked {private}"
                );
            }
            assert!(exported.contains(&format!("\"id\": \"{project}\"")));
            assert!(exported.contains("\"kind\": \"partial\""));
            assert!(exported.contains("\"customized\": false"));
            assert!(exported.contains(detected["observation_hash"].as_str().unwrap()));
        }
        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn public_export_omits_freeform_aliases_and_corrupt_log_bytes() {
        const FAKE_ALIAS: &str = "anon:0123456789abcdef0123456789abcdef";
        const ACTIVE_GUIDE: &str = "docs/PRIVATE-ACTIVATED-GUIDANCE.md";
        let caller_ids = ["PRIVATE-CUSTOMER-SECRET", FAKE_ALIAS];
        let root =
            std::env::temp_dir().join(format!("PRIVATE-ACCESS-FOLDER-{}", uuid::Uuid::new_v4()));
        let paths = InstancePaths::resolve(Some(root.clone())).unwrap();
        std::fs::create_dir_all(&paths.state).unwrap();
        std::fs::create_dir_all(paths.artifacts.join("worktrees")).unwrap();
        let project_root = root.clone();
        let repository = tokio::task::spawn_blocking(move || {
            let repo = crate::server::web_operation_tests::server_test_repository(&project_root, 1);
            std::fs::create_dir(repo.root.join("docs")).unwrap();
            std::fs::write(repo.root.join(ACTIVE_GUIDE), b"Project guidance\n").unwrap();
            repo
        })
        .await
        .unwrap();
        let store = Store::open(&paths.database).unwrap();
        {
            let connection = store.lock().unwrap();
            let now = "2026-10-29T00:00:00Z";
            let (definition, definition_hash) =
                crate::workflow::ensure_single_agent_definition(&connection, now).unwrap();
            connection.execute(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                 VALUES('export-project','Private project',?1,?2,?3,'2026-10-29','2026-10-29')",
                params![repository.root.to_string_lossy(), repository.identity, repository.head],
            ).unwrap();
            connection.execute_batch(r#"INSERT INTO tasks(id,project_id,title,lifecycle,attention,created_at,updated_at)
                VALUES('export-task','export-project','PRIVATE-TASK-TITLE','in_progress','needs_input','2026-10-29','2026-10-29');
                INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                SELECT 'export-attempt','export-task','export-context','agent_execution',base_revision,1,'needs_input','2026-10-29','2026-10-29'
                FROM projects WHERE id='export-project';
                INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                VALUES('export-generation','export-attempt','implementer','codex',1,1,'exited','export-authority','2026-10-29','2026-10-29');
                INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,launch_state,exit_json,created_at,updated_at)
                VALUES('export-session','export-generation','codex','exited','{}','synthetic','export-epoch','finished',
                    '{"success":false,"code":7,"process_group_quiescent":true,"output_tail":"PRIVATE-TRANSCRIPT-TAIL"}',
                    '2026-10-29','2026-10-29');"#).unwrap();
            connection.execute("INSERT INTO execution_config_revisions(id,project_id,revision,config_json,content_hash,approved_at,created_at)
                VALUES('export-config','export-project',1,?1,printf('%064d',10),?2,?2)",params![serde_json::json!({"schema":1,"base_revision":repository.head,"guidance":[{"path":"docs/PRIVATE-GUIDANCE.md","sha256":"d".repeat(64),"bytes":64}],"documentation_policy":"PRIVATE-DOCUMENTATION","testing_coverage":"moderate",
                    "PRIVATE-FUTURE-KEY":{"id":"PRIVATE-FUTURE-VALUE","task_access":"PRIVATE-ACCESS-ALIAS",
                        "integration_ref":"PRIVATE-REF-ALIAS"}
                }).to_string(),now]).unwrap();
            connection.execute_batch("INSERT INTO execution_verification_checks(id,execution_config_revision_id,check_key,command_kind,executable,arguments_json,shell_command,cwd,timeout_seconds,acceptance_rows_json,relevant_inputs_json,invalidation_json,original_text)
                VALUES('export-check','export-config','focused','exact_argv','true','[]',NULL,'.',30,
                    '[\"PRIVATE-ACCEPTANCE-TEXT\"]','[\"src/PRIVATE-REPOSITORY-PATH.rs\"]','[]','PRIVATE-CHECK-DESCRIPTION');
                INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                VALUES('export-held','export-held-operation','service','single_agent.attempt.held','attempt','export-attempt','{\"reason\":\"PRIVATE-HELD-REASON\"}','2026-10-29');").unwrap();
            connection.execute("INSERT INTO task_workflow_selections(task_id,family,definition_id,execution_config_revision_id,selection_revision,selection_hash,admission_state,created_at,updated_at)
                VALUES('export-task','single_agent',?1,'export-config',1,'selection-hash','draft',?2,?2)",params![definition,now]).unwrap();
            connection.execute("INSERT INTO workflow_run_bindings(attempt_id,family,definition_id,definition_hash,definition_state,evaluator_revision,execution_config_revision_id,execution_config_hash,selection_hash,scope_hash,created_at)
                VALUES('export-attempt','single_agent',?1,?2,'available',1,'export-config',printf('%064d',10),'selection-hash','scope-hash',?3)",params![definition,definition_hash,now]).unwrap();
            connection.execute("INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at)
                VALUES('export-report','export-operation','export-session','export-generation','result_ready','PRIVATE-SUMMARY','[]',?1,?2)",params![serde_json::json!({"acceptance_rows":[{"criterion":"PRIVATE-CRITERION","status":"met","evidence":[]}]}).to_string(),now]).unwrap();
            connection.execute("INSERT INTO workflow_result_bindings(id,attempt_id,role_result_id,role_generation_id,session_id,transcript_epoch,criteria_hash,evidence_hash,profile_binding_hash,selected_check_revision,state,created_at,updated_at)
                VALUES('export-result','export-attempt','export-report','export-generation','export-session','export-epoch','criteria-hash','evidence-hash','profile-hash',0,'superseded',?1,?1)",params![now]).unwrap();
            connection
                .execute_batch(
                    r#"INSERT INTO check_suites(id,project_id,name,position,executable,arguments_json,
                        timeout_seconds,created_at,updated_at)
                    VALUES('export-suite','export-project','PRIVATE-SUITE-NAME',0,'true','[]',30,
                        '2026-10-29','2026-10-29');
                    INSERT INTO check_runs(id,attempt_id,candidate_hash,check_id,executable,arguments_json,
                        cwd,status,launch_state,exit_code,suite_name,check_suite_version,
                        acceptance_coverage_json,created_at)
                    SELECT 'export-run','export-attempt',printf('%064d',2),c.id,c.executable,
                        c.arguments_json,c.cwd,'finished','finished',0,s.name,s.version,
                        c.acceptance_rows_json,'2026-10-29'
                    FROM execution_verification_checks c CROSS JOIN check_suites s
                    WHERE c.id='export-check' AND s.id='export-suite';
                    INSERT INTO trip_config_revisions(id,project_id,revision,state,config_json,adapters_json,
                        preflight_json,verification_json,source_hash,overlay_hash,configuration_hash,created_at)
                    VALUES('export-trip-config','export-project',1,'activated','{}','{}','[]','{}',
                        'source-hash','overlay-hash',printf('%064d',1),'2026-10-29');
                    INSERT INTO project_profile_sets(id,project_id,name,current_revision,version,created_at,updated_at)
                    VALUES('export-profile-set','export-project','PRIVATE-PROFILE-SET-NAME',1,1,
                        '2026-10-29','2026-10-29');
                    INSERT INTO project_profile_set_revisions(id,profile_set_id,revision,roles_json,
                        config_revision_id,configuration_hash,created_at)
                    VALUES('export-profile-revision','export-profile-set',1,'{}','export-trip-config',
                        printf('%064d',1),'2026-10-29');
                    INSERT INTO task_recipes(id,project_id,name,current_revision,version,created_at,updated_at)
                    VALUES('export-recipe','export-project','PRIVATE-RECIPE-NAME',1,1,
                        '2026-10-29','2026-10-29');
                    INSERT INTO task_recipe_revisions(id,recipe_id,revision,title,description,
                        acceptance_criteria_json,priority,profile_revision_id,required_check_ids_json,
                        config_revision_id,configuration_hash,workflow_version,workflow_hash,created_at)
                    VALUES('export-recipe-revision','export-recipe',1,'PRIVATE-TASK-TITLE','',
                        '[]',0,'export-profile-revision','[]','export-trip-config',
                        printf('%064d',1),'fixture','workflow-hash','2026-10-29');
                    INSERT INTO recipe_schedules(id,project_id,name,recipe_revision_id,cadence,
                        anchor_utc,paused,version,created_at,updated_at)
                    VALUES('export-schedule','export-project','PRIVATE-SCHEDULE-NAME',
                        'export-recipe-revision','daily','2026-10-29T00:00:00Z',1,1,
                        '2026-10-29','2026-10-29');"#,
                )
                .unwrap();
            connection.execute(
                "UPDATE trip_config_revisions SET config_json=?1,adapters_json=?2,verification_json=?3 WHERE id='export-trip-config'",
                params![
                    serde_json::json!({
                        "project_name":"PRIVATE-ACTIVATED-PROJECT",
                        "guidance":[ACTIVE_GUIDE],
                        "documentation":{"no_change_text":"PRIVATE-ACTIVATED-DOCUMENTATION"},
                        "verification":{"focused":["PRIVATE-CONFIG-FOCUSED"],"broad":["PRIVATE-CONFIG-BROAD"],"cleanup":["PRIVATE-CONFIG-CLEANUP"]},
                        "extension":{"arbitrary":"PRIVATE-CONFIG-EXTENSION"}
                    }).to_string(),
                    serde_json::json!({"custom":{"arbitrary":"PRIVATE-ADAPTER-EXTENSION"}}).to_string(),
                    serde_json::json!({"focused":["PRIVATE-VERIFICATION-FOCUSED"],"broad":["PRIVATE-VERIFICATION-BROAD"],"cleanup":["PRIVATE-VERIFICATION-CLEANUP"]}).to_string(),
                ],
            ).unwrap();
            connection.execute_batch(r#"
                INSERT INTO trip_project_state(project_id,readiness,reason,detected_installation,active_config_revision_id,updated_at)
                VALUES('export-project','ready','fixture','compatible','export-trip-config','2026-10-29');
                INSERT INTO implementation_lanes(id,attempt_id,lane_key,owned_paths_json,shared_paths_json,
                    protected_paths_json,dependencies_json,source_hashes_json,frozen_seams_hash,state,receipt_json,created_at,updated_at)
                VALUES('export-lane','export-attempt','lane-one','["src/PRIVATE-OWNED-PATH.rs"]',
                    '["src/PRIVATE-SHARED-PATH.rs"]','["src/PRIVATE-PROTECTED-PATH.rs"]','[]',
                    '{"src/PRIVATE-SOURCE-KEY.rs":{"hash":"source-hash"}}',printf('%064d',3),'yielded',
                    '{"changed_paths":["src/PRIVATE-RECEIPT-PATH.rs"],"source_hashes":{"src/PRIVATE-RECEIPT-KEY.rs":"hash"},"arbitrary":"PRIVATE-RECEIPT-EXTENSION"}',
                    '2026-10-29','2026-10-29');
                INSERT INTO trip_integration_requests(id,attempt_id,capsule_json,requested_by_generation_id,state,created_at)
                VALUES('export-integration','export-attempt',
                    '{"ordered_lanes":["lane-one"],"merge_strategy":"PRIVATE-MERGE-STRATEGY","verification_boundary":"PRIVATE-VERIFICATION-BOUNDARY","worktree_scope":{"paths":["src/PRIVATE-CAPSULE-PATH.rs"],"attribution":{"src/PRIVATE-ATTRIBUTION-KEY.rs":"lane-one"}},"arbitrary":"PRIVATE-CAPSULE-EXTENSION"}',
                    'export-generation','requested','2026-10-29');
                INSERT INTO trip_explorer_decisions(id,attempt_id,stage,census_json,trigger,activated,limits_json,candidate_hash,created_at)
                VALUES('export-explorer','export-attempt','planning','{"arbitrary":"PRIVATE-CENSUS-EXTENSION"}',
                    'multi_module',1,'{"question":"PRIVATE-EXPLORER-QUESTION","max_words":100,"arbitrary":"PRIVATE-LIMITS-EXTENSION"}',
                    printf('%064d',4),'2026-10-29');
                INSERT INTO trip_explorer_extensions(id,attempt_id,stage,justification,authorized_at)
                VALUES('export-extension','export-attempt','rescue','PRIVATE-EXPLORER-JUSTIFICATION','2026-10-29');
                UPDATE sessions SET process_identity_json='{}' WHERE id='export-session';
                INSERT INTO cmux_task_workspaces(id,service_boot_id,task_id,generation,state,created_at,updated_at)
                VALUES('export-cmux-workspace','export-boot','export-task',1,'unknown','2026-10-29','2026-10-29');
                INSERT INTO cmux_session_surfaces(id,task_workspace_id,service_boot_id,session_id,role_generation_id,
                    transcript_epoch,process_identity_json,binding_revision,surface_state,attachment_state,
                    desired_input_state,actual_input_state,last_error,created_at,updated_at)
                VALUES('export-cmux-surface','export-cmux-workspace','export-boot','export-session','export-generation',
                    'export-epoch','{}',1,'unknown','pending','view_only','blocked',
                    'PRIVATE-CMUX-ERROR /private/PRIVATE-CMUX-PATH.sock','2026-10-29','2026-10-29');
                INSERT INTO trip_setup_operations(id,project_id,discovery_attempt_id,state,target_inventory_json,proposal_json,created_at,updated_at)
                VALUES('export-setup','export-project','export-attempt','activated','{}','{}','2026-10-29','2026-10-29');
                UPDATE attempts SET setup_operation_id='export-setup' WHERE id='export-attempt';
                INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
                VALUES('export-setup-stop','export-attempt','setup_manager_change','held',1,
                    '{"signal_delivery":{"state":"failed","error":"PRIVATE-SIGNAL-ERROR /private/PRIVATE-SIGNAL-PATH.sock"}}',
                    '2026-10-29','2026-10-29');
            "#).unwrap();
            for id in caller_ids {
                connection.execute(
                    "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at,requested_operation_id)
                     VALUES(?1,'export-attempt','main_checkout_verify','native_requested',
                        1,'{}','2026-10-29','2026-10-29',?1)",
                    params![id],
                ).unwrap();
            }
            connection.execute(
                "INSERT INTO capabilities(id,provider,executable_version,role,mode,config_hash,status,proof_json,checked_at)
                 VALUES('export-capability','codex','synthetic','implementer','main_checkout',printf('%064d',5),'supported',?1,?2)",
                params![serde_json::json!({
                    "qualification_contract":"functional-v2",
                    "session_id":"export-session",
                    "configured_protections":{
                        "checkout_scope":{
                            "root":"/private/PRIVATE-PROOF-CHECKOUT",
                            "protected_roots":["/private/PRIVATE-PROOF-PROTECTED"]
                        },
                        "denied_read_floor":{"additional_denied_roots":["/private/PRIVATE-PROOF-DENIAL"]}
                    },
                    "retained_observations":{"diagnostic_input":{"prompt":"PRIVATE-PROOF-PROMPT"}},
                    "evidence_reference":"PRIVATE-PROOF-EVIDENCE"
                }).to_string(),now],
            ).unwrap();
            // Structured TRIP check contracts retain arbitrary invalidation objects
            // and acceptance-row members, unlike the typed result report DTO.
            connection.execute(
                "INSERT INTO trip_verification_checks(id,project_id,config_revision_id,check_key,category,command_kind,
                    shell_command,cwd,timeout_seconds,acceptance_rows_json,relevant_inputs_json,invalidation_json,original_text)
                 VALUES('export-trip-check','export-project','export-trip-config','focused_1','focused','exact_shell',
                    'echo PRIVATE-ACCESS-COMMAND','.',30,?1,'[]',?2,'true')",
                params![serde_json::json!([
                    {"status":"met","note":"PRIVATE-TRIP-ACCEPTANCE-NOTE","extension":{"arbitrary":"PRIVATE-TRIP-ACCEPTANCE-EXTENSION"}},
                    {"status":"unmet","criterion":"PRIVATE-TRIP-UNMET-CRITERION"},
                    {"status":"PRIVATE-TRIP-ACCEPTANCE-STATUS"}
                ]).to_string(),serde_json::json!({"dependency":"/private/PRIVATE-TRIP-INVALIDATION"}).to_string()],
            ).unwrap();
            let profile = serde_json::json!({
                "adapter":"codex","provider":"codex","model":"model","effort":"high",
                "authority":"workspace-write","session":"retained",
                "notes":"PRIVATE-SELECTED-PROFILE-NOTE",
                "private_location":"/private/PRIVATE-SELECTED-PROFILE-PATH"
            });
            connection.execute(
                "INSERT INTO trip_setup_profile_selections(setup_operation_id,role,selection_state,profile_json,profile_hash,selected_at)
                 VALUES('export-setup','implementer','selected',?1,printf('%064d',6),?2)",
                params![profile.to_string(),now],
            ).unwrap();
            connection.execute(
                "INSERT INTO trip_setup_profile_selections(setup_operation_id,role,selection_state,profile_json,profile_hash,selected_at)
                 VALUES('export-setup','manager','selected',?1,printf('%064d',7),?2)",
                params![serde_json::json!({"provider":"codex","model":"PRIVATE-MANAGER-PROFILE-MODEL","effort":"high"}).to_string(),now],
            ).unwrap();
            connection.execute(
                "INSERT INTO trip_runtime_admissions(id,project_id,scope_hash,state,fresh_call_count,created_at,updated_at)
                 VALUES('export-runtime-admission','export-project',printf('%064d',9),'prepared',0,?1,?1)",
                params![now],
            ).unwrap();
            connection.execute(
                "INSERT INTO trip_runtime_probes(admission_id,role,launch_config_json,profile_json,profile_hash,
                    project_config_revision_id,project_configuration_hash,adapter_name,adapter_hash,capability_key,
                    capability_identity_json,fixture_project_id,fixture_repository_identity,fixture_root,nonce,state,created_at,updated_at)
                 VALUES('export-runtime-admission','implementer','{}',?1,printf('%064d',8),
                    'export-trip-config',printf('%064d',1),'codex','export-adapter-hash',printf('%064d',5),
                    '{}','export-project','export-repository','/unused/export-fixture','fixture-nonce','prepared',?2,?2)",
                params![profile.to_string(),now],
            ).unwrap();
            connection.execute_batch(r#"
                UPDATE sessions SET native_session_id='export-native-session',initial_hook_event_boundary_rowid=0
                    WHERE id='export-session';
                INSERT INTO hook_events(id,session_id,role_generation_id,provider,event_name,native_session_id,
                    payload_json,peer_pid,peer_process_group_id,peer_start_marker,provenance_state,received_at)
                VALUES('export-start-hook','export-session','export-generation','codex','SessionStart','export-native-session',
                    '{}',1,1,'fixture','managed_process_group_untrusted_payload','2026-10-29T00:00:00Z');
                INSERT INTO hook_events(id,session_id,role_generation_id,provider,event_name,native_session_id,
                    payload_json,peer_pid,peer_process_group_id,peer_start_marker,provenance_state,received_at)
                VALUES('export-failure-hook','export-session','export-generation','codex','StopFailure','export-native-session',
                    '{"error":"PRIVATE-NATIVE-ERROR /private/PRIVATE-NATIVE-ERROR-PATH"}',1,1,'fixture',
                    'managed_process_group_untrusted_payload','2026-10-29T00:00:01Z');
            "#).unwrap();
        }
        let role_names = [
            "manager",
            "explorer",
            "plan_reviewer",
            "implementer",
            "code_reviewer",
            "final_verifier",
        ];
        let mut roles = serde_json::Map::new();
        for role in role_names {
            roles.insert(
                role.into(),
                serde_json::json!({"provider":"codex","model":"model","effort":"high"}),
            );
        }
        roles.get_mut("manager").unwrap()["notes"] = "PRIVATE-PROFILE-SET-NOTE".into();
        roles.get_mut("manager").unwrap()["extension"] = serde_json::json!({
            "private_location":"/Users/person/PRIVATE-PROFILE-SET-PATH"
        });
        let guidance_path = "docs/PRIVATE-RECOVERY-GUIDANCE.md";
        let workspace = root.join("guidance-workspace");
        std::fs::create_dir_all(workspace.join("docs")).unwrap();
        std::fs::write(workspace.join(guidance_path), b"approved guidance\n").unwrap();
        let policy = serde_json::json!({
            "kind":"activated_project","workflow_id":crate::trip::WORKFLOW_ID,
            "upstream_source_hash":crate::trip::source_hash(),
            "overlay_hash":crate::trip::overlay_hash(),
            "manifest_hash":hex::encode(Sha256::digest(b"export policy manifest")),
            "files":{(guidance_path):hex::encode(Sha256::digest(b"approved guidance\n"))},
            "task_profiles":role_names.map(|role|serde_json::json!({
                "role":role,"settings_revision":1,"profile":{},"source":"project_default",
                "profile_hash":"profile-hash","project_config_revision_id":"export-trip-config",
                "project_configuration_hash":format!("{:064}", 1),
                "adapter":"codex","adapter_hash":"adapter-hash","capability_id":"export-capability",
                "capability_key":"capability-hash","capability_proof_hash":"proof-hash"
            })),
            "base_project_configuration_distinct":true,
        });
        let saved_profiles = {
            let mut connection = store.lock().unwrap();
            let transaction = connection.transaction().unwrap();
            transaction.execute(
                "UPDATE trip_project_state SET workflow_id=?1,package_version=?2,upstream_source_hash=?3,overlay_hash=?4
                 WHERE project_id='export-project'",
                params![crate::trip::WORKFLOW_ID,crate::trip::PACKAGE_VERSION,crate::trip::source_hash(),crate::trip::overlay_hash()],
            ).unwrap();
            let saved = crate::recipes::apply_command(
                &transaction,
                &store.compatibility_bundles,
                &crate::domain::HumanCommand::UpsertProfileSet {
                    operation_id: "export-opaque-profile-operation".into(),
                    project_id: "export-project".into(),
                    profile_set_id: None,
                    expected_version: None,
                    name: "ZZ opaque profiles".into(),
                    roles: roles.into(),
                },
                "2026-10-29T00:00:00Z",
            )
            .unwrap();
            transaction.execute_batch(
                "INSERT INTO tasks(id,project_id,title,lifecycle,attention,created_at,updated_at)
                 VALUES('export-guidance-task','export-project','Guidance task','in_progress','needs_input','2026-10-29','2026-10-29');
                 INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                 SELECT 'export-guidance-attempt','export-guidance-task','export-guidance-context','implementation',base_revision,1,'held','2026-10-29','2026-10-29'
                 FROM projects WHERE id='export-project';
                 INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
                 VALUES('export-guidance-recovery','export-guidance-attempt','attention_required',
                 '{\"kind\":\"coordinator_failure\",\"operation\":\"guidance_delivery\",\"effect_certainty\":\"none\"}',
                 '2026-10-29','2026-10-29');"
            ).unwrap();
            transaction.execute(
                "UPDATE attempts SET workflow_version=?1,workflow_hash=?2,legacy_migration_required=0 WHERE id='export-guidance-attempt'",
                params![crate::trip::WORKFLOW_ID,crate::workflow_resources::workflow_hash()],
            ).unwrap();
            transaction.execute(
                "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
                 VALUES('export-guidance-workspace','export-guidance-attempt',?3,?1,?4,?4,?2,'ready','2026-10-29','2026-10-29')",
                params![workspace.to_string_lossy(),policy.to_string(),repository.identity,repository.head],
            ).unwrap();
            assert!(crate::workflow::failed_step_prerequisite(
                &transaction,
                "export-guidance-attempt",
                Some("guidance_delivery")
            )
            .is_none());
            transaction.commit().unwrap();
            saved
        };
        std::fs::write(workspace.join(guidance_path), b"changed guidance\n").unwrap();
        {
            let connection = store.lock().unwrap();
            crate::workspace::branch::register(
                &connection,
                "export-project",
                crate::workspace::branch::registration_input(&repository).unwrap(),
            )
            .unwrap();
            connection
                .execute_batch(
                    r#"
                INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
                VALUES('export-draft','export-project','Draft','backlog','2026-10-29','2026-10-29');
                INSERT INTO task_dependencies(task_id,depends_on_task_id,integration_ref,created_at)
                VALUES('export-draft','export-task','refs/heads/PRIVATE-INTEGRATION','2026-10-29');
            "#,
                )
                .unwrap();
            let (branch, head) =
                crate::workspace::branch::draft_choice(&connection, "export-project", None)
                    .unwrap();
            crate::workspace::branch::record(&connection, "export-draft", &branch, &head).unwrap();
            for role in role_names {
                connection.execute(
                    r#"INSERT INTO role_settings(id,task_id,role,revision,config_json,created_at)
                       VALUES(?1,'export-draft',?2,1,
                       '{"provider":"codex","model":"PRIVATE-ACCESS-AGENT","effort":"high"}','2026-10-29')"#,
                    params![format!("export-{role}"), role],
                ).unwrap();
            }
        }
        let sentinels = [
            "PRIVATE-CUSTOMER-SECRET",
            FAKE_ALIAS,
            "PRIVATE-ACCESS-FOLDER",
            "PRIVATE-ACCESS-AGENT",
            "PRIVATE-ACCESS-COMMAND",
            "PRIVATE-INTEGRATION",
            "PRIVATE-FUTURE-KEY",
            "PRIVATE-FUTURE-VALUE",
            "PRIVATE-ACCESS-ALIAS",
            "PRIVATE-REF-ALIAS",
            "PRIVATE-SUMMARY",
            "PRIVATE-CRITERION",
            "PRIVATE-DOCUMENTATION",
            "PRIVATE-GUIDANCE",
            "PRIVATE-TASK-TITLE",
            "PRIVATE-ACCEPTANCE-TEXT",
            "PRIVATE-REPOSITORY-PATH",
            "PRIVATE-CHECK-DESCRIPTION",
            "PRIVATE-HELD-REASON",
            "PRIVATE-TRANSCRIPT-TAIL",
            "PRIVATE-SUITE-NAME",
            "PRIVATE-PROFILE-SET-NAME",
            "PRIVATE-RECIPE-NAME",
            "PRIVATE-SCHEDULE-NAME",
            "PRIVATE-ACTIVATED-PROJECT",
            "PRIVATE-ACTIVATED-GUIDANCE",
            "PRIVATE-ACTIVATED-DOCUMENTATION",
            "PRIVATE-CONFIG-FOCUSED",
            "PRIVATE-CONFIG-BROAD",
            "PRIVATE-CONFIG-CLEANUP",
            "PRIVATE-CONFIG-EXTENSION",
            "PRIVATE-ADAPTER-EXTENSION",
            "PRIVATE-VERIFICATION-FOCUSED",
            "PRIVATE-VERIFICATION-BROAD",
            "PRIVATE-VERIFICATION-CLEANUP",
            "PRIVATE-OWNED-PATH",
            "PRIVATE-SHARED-PATH",
            "PRIVATE-PROTECTED-PATH",
            "PRIVATE-SOURCE-KEY",
            "PRIVATE-RECEIPT-PATH",
            "PRIVATE-RECEIPT-KEY",
            "PRIVATE-RECEIPT-EXTENSION",
            "PRIVATE-MERGE-STRATEGY",
            "PRIVATE-VERIFICATION-BOUNDARY",
            "PRIVATE-CAPSULE-PATH",
            "PRIVATE-ATTRIBUTION-KEY",
            "PRIVATE-CAPSULE-EXTENSION",
            "PRIVATE-CENSUS-EXTENSION",
            "PRIVATE-EXPLORER-QUESTION",
            "PRIVATE-LIMITS-EXTENSION",
            "PRIVATE-EXPLORER-JUSTIFICATION",
            "PRIVATE-CMUX-ERROR",
            "PRIVATE-CMUX-PATH",
            "PRIVATE-SIGNAL-ERROR",
            "PRIVATE-SIGNAL-PATH",
            "PRIVATE-PROOF-CHECKOUT",
            "PRIVATE-PROOF-PROTECTED",
            "PRIVATE-PROOF-DENIAL",
            "PRIVATE-PROOF-PROMPT",
            "PRIVATE-PROOF-EVIDENCE",
            "PRIVATE-TRIP-ACCEPTANCE-NOTE",
            "PRIVATE-TRIP-ACCEPTANCE-EXTENSION",
            "PRIVATE-TRIP-UNMET-CRITERION",
            "PRIVATE-TRIP-ACCEPTANCE-STATUS",
            "PRIVATE-TRIP-INVALIDATION",
            "PRIVATE-SELECTED-PROFILE-NOTE",
            "PRIVATE-SELECTED-PROFILE-PATH",
            "PRIVATE-MANAGER-PROFILE-MODEL",
            "PRIVATE-NATIVE-ERROR",
            "PRIVATE-NATIVE-ERROR-PATH",
            "PRIVATE-PROFILE-SET-NOTE",
            "PRIVATE-PROFILE-SET-PATH",
            "PRIVATE-RECOVERY-GUIDANCE",
        ];
        let projected = crate::workflow::state(&store).unwrap();
        for id in caller_ids {
            assert!(projected.controls.iter().any(|control| {
                control["kind"] == "main_checkout_verify" && control["id"] == id
            }));
        }
        let draft = projected
            .tasks
            .iter()
            .find(|task| task.id == "export-draft")
            .unwrap();
        assert_eq!(
            draft.task_access["state"], "available",
            "Draft access reason: {}",
            draft.task_access["reason"]
        );
        for (key, canary) in [
            ("checks", "PRIVATE-ACCESS-COMMAND"),
            ("agents", "PRIVATE-ACCESS-AGENT"),
            ("folder", "PRIVATE-ACCESS-FOLDER"),
        ] {
            assert!(draft.task_access[key].to_string().contains(canary));
        }
        assert_eq!(
            draft.dependencies[0]["integration_ref"],
            "refs/heads/PRIVATE-INTEGRATION"
        );
        let profiles = projected
            .profile_sets
            .iter()
            .find(|profiles| profiles["id"] == saved_profiles.entity_id)
            .unwrap();
        assert_eq!(profiles["roles"].as_object().unwrap().len(), 6);
        assert_eq!(
            profiles["roles"]["manager"]["notes"],
            "PRIVATE-PROFILE-SET-NOTE"
        );
        assert_eq!(
            profiles["roles"]["manager"]["extension"]["private_location"],
            "/Users/person/PRIVATE-PROFILE-SET-PATH"
        );
        let recovery = projected
            .recovery
            .iter()
            .find(|record| record["id"] == "export-guidance-recovery")
            .unwrap();
        assert_eq!(
            recovery["retry_prerequisite"],
            format!("worktree policy file changed after verified materialization: {guidance_path}")
        );
        let recovery_action = projected
            .continuation_actions
            .iter()
            .find(|action| action.binding["recovery_id"] == "export-guidance-recovery")
            .unwrap();
        assert_eq!(
            recovery_action.binding["retry_prerequisite"],
            recovery["retry_prerequisite"]
        );
        assert_eq!(recovery_action.binding["retry_enabled"], false);
        let attention = projected
            .attention
            .iter()
            .find(|item| item.task_title.as_deref() == Some("PRIVATE-TASK-TITLE"))
            .unwrap();
        assert_eq!(
            attention.target.as_ref().unwrap().task_id(),
            Some("export-task")
        );
        let check = &projected.workflow_execution[0].configurations[0].checks[0];
        assert_eq!(check["acceptance_rows"][0], "PRIVATE-ACCEPTANCE-TEXT");
        assert_eq!(
            check["relevant_inputs"][0],
            "src/PRIVATE-REPOSITORY-PATH.rs"
        );
        assert_eq!(
            projected.active_sessions[0]["exit_reason"],
            "PRIVATE-TRANSCRIPT-TAIL"
        );
        assert_eq!(
            projected.checks[0]["acceptance_coverage"][0],
            "PRIVATE-ACCEPTANCE-TEXT"
        );
        assert_eq!(projected.checks[0]["suite_name"], "PRIVATE-SUITE-NAME");
        assert_eq!(projected.check_suites[0]["name"], "PRIVATE-SUITE-NAME");
        assert_eq!(
            projected.profile_sets[0]["name"],
            "PRIVATE-PROFILE-SET-NAME"
        );
        assert_eq!(projected.task_recipes[0]["name"], "PRIVATE-RECIPE-NAME");
        assert_eq!(
            projected.recipe_schedules[0]["name"],
            "PRIVATE-SCHEDULE-NAME"
        );
        assert_eq!(
            projected.recipe_schedules[0]["recipe_name"],
            "PRIVATE-RECIPE-NAME"
        );
        assert_eq!(
            projected.projects[0].trip["configuration"]["config"]["project_name"],
            "PRIVATE-ACTIVATED-PROJECT"
        );
        assert_eq!(
            projected.projects[0].trip["configuration"]["config"]["guidance"][0],
            ACTIVE_GUIDE
        );
        assert_eq!(projected.trip_lanes[0]["id"], "export-lane");
        assert_eq!(projected.trip_explorer[0]["id"], "export-explorer");
        assert_eq!(
            projected.active_sessions[0]["cmux_surface"]["last_error"],
            "PRIVATE-CMUX-ERROR /private/PRIVATE-CMUX-PATH.sock"
        );
        assert_eq!(
            projected.trip_setups[0]["manager_control"]["hold"]["signal_delivery_error"],
            "PRIVATE-SIGNAL-ERROR /private/PRIVATE-SIGNAL-PATH.sock"
        );
        assert_eq!(
            projected.capabilities[0]["proof"]["configured_protections"]["checkout_scope"]["root"],
            "/private/PRIVATE-PROOF-CHECKOUT"
        );
        assert_eq!(
            projected.active_sessions[0]["native_turn"]["failure"]["provider_error"],
            "PRIVATE-NATIVE-ERROR /private/PRIVATE-NATIVE-ERROR-PATH"
        );
        assert_eq!(
            projected.trip_checks[0]["invalidation"]["dependency"],
            "/private/PRIVATE-TRIP-INVALIDATION"
        );
        let setup = &projected.trip_setups[0];
        let implementer = setup["selected_profiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|selection| selection["role"] == "implementer")
            .unwrap();
        assert_eq!(
            implementer["profile"]["notes"],
            "PRIVATE-SELECTED-PROFILE-NOTE"
        );
        assert_eq!(
            setup["runtime_admissions"][0]["probes"][0]["profile"]["notes"],
            "PRIVATE-SELECTED-PROFILE-NOTE"
        );
        for alias in ["current", "requested"] {
            assert_eq!(
                setup["manager_control"][alias]["model"],
                "PRIVATE-MANAGER-PROFILE-MODEL"
            );
        }
        let sanitized = sanitize_state(serde_json::to_value(&projected).unwrap());
        assert_eq!(sanitize_state(sanitized.clone()), sanitized);
        let sanitized_profiles = sanitized["profile_sets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|profiles| profiles["id"] == saved_profiles.entity_id)
            .unwrap();
        assert_eq!(
            sanitized_profiles["roles"],
            "[OMITTED FROM SANITIZED EXPORT]"
        );
        assert_eq!(
            sanitized_profiles["revision_id"],
            saved_profiles.detail["revision_id"]
        );
        assert_eq!(
            sanitized_profiles["configuration_hash"],
            format!("{:064}", 1)
        );
        let recovery_alias = fixture_alias("export-guidance-recovery");
        let sanitized_recovery = sanitized["recovery"]
            .as_array()
            .unwrap()
            .iter()
            .find(|record| record["id"] == recovery_alias)
            .unwrap();
        assert_eq!(
            sanitized_recovery["retry_prerequisite"],
            "[OMITTED FROM SANITIZED EXPORT]"
        );
        assert_eq!(
            sanitized_recovery["attempt_id"],
            fixture_alias("export-guidance-attempt")
        );
        assert_eq!(sanitized_recovery["state"], "attention_required");
        let sanitized_action = sanitized["continuation_actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|action| action["binding"]["recovery_id"] == recovery_alias)
            .unwrap();
        assert_eq!(
            sanitized_action["binding"]["retry_prerequisite"],
            "[OMITTED FROM SANITIZED EXPORT]"
        );
        assert_eq!(sanitized_action["binding"]["retry_enabled"], false);
        assert_eq!(
            sanitized["trip_checks"][0]["acceptance_rows"],
            serde_json::json!([
                {"status":"met"}, {"status":"unmet"}, "[OMITTED FROM SANITIZED EXPORT]"
            ])
        );
        let state = serde_json::to_string(&projected).unwrap();
        for sentinel in sentinels {
            assert!(
                state.contains(sentinel),
                "missing fixture projection {sentinel}"
            );
        }
        let mut diagnostic_attention = attention.clone();
        diagnostic_attention.details = Some("PRIVATE-PROVIDER-ERROR".into());
        let checkout_scope = crate::domain::TaskCheckoutScope {
            task_id: "export-task".into(),
            project_id: "export-project".into(),
            checkout_root: "/PRIVATE-CHECKOUT-ROOT/project".into(),
            repository_identity: "git:/PRIVATE-CHECKOUT-ROOT/project/.git".into(),
            workspace_mode: crate::domain::WorkspaceMode::MainCheckout,
            selection_revision: 1,
            selection_hash: "selection-hash".into(),
            writer_policy_hash: "writer-policy-hash".into(),
            configuration_hash: format!("{:064}", 10),
            scope_hash: "c".repeat(64),
        };
        let aliases = sanitize_state(serde_json::json!({
            "attention": [diagnostic_attention],
            "tasks": [{"workflow":{"checkout_scope":checkout_scope}}],
        }));
        for private in ["PRIVATE-PROVIDER-ERROR", "PRIVATE-CHECKOUT-ROOT"] {
            assert!(!aliases.to_string().contains(private), "leaked {private}");
        }
        assert_eq!(
            aliases["tasks"][0]["workflow"]["checkout_scope"]["scope_hash"],
            "c".repeat(64)
        );
        assert_eq!(
            aliases["attention"][0]["target"]["task_id"],
            fixture_alias("export-task")
        );
        let sink = DiagnosticSink::new(paths.logs.clone()).unwrap();
        std::fs::write(
            paths.logs.join("agentpane.jsonl"),
            b"{\"private\":\"CORRUPT-PRIVATE-BYTES\xf0\x9f",
        )
        .unwrap();
        sink.record(
            "PRIVATE-SEVERITY",
            "echo PRIVATE-EVENT",
            "/private/PRIVATE-COMPONENT",
            "PRIVATE-OUTCOME",
            Some("/private/PRIVATE-OPERATION"),
            serde_json::json!({}),
        )
        .unwrap();
        for code in ["private-customer-code", "coordinator.tick"] {
            sink.record(
                "info",
                code,
                "private-component",
                "private-outcome",
                None,
                serde_json::json!({}),
            )
            .unwrap();
        }
        for id in caller_ids {
            sink.record(
                "warn",
                "human.command.rejected",
                "server",
                "rejected",
                Some(id),
                serde_json::json!({}),
            )
            .unwrap();
        }
        sink.record(
            "info",
            "service.started",
            "server",
            "success",
            Some("export-diagnostic-operation"),
            serde_json::json!({
                "cause":"PRIVATE-DIAGNOSTIC-CAUSE /private/PRIVATE-DIAGNOSTIC-PATH.rs",
                "message":"password=\"prefix\n\\\"PRIVATE-DIAGNOSTIC-PASSWORD\"",
                "extension":{"arbitrary":"PRIVATE-DIAGNOSTIC-EXTENSION"},
                "candidate_hash":"a".repeat(64),
                "scope_hash":"PRIVATE-INVALID-HASH",
            }),
        )
        .unwrap();
        assert!(!String::from_utf8_lossy(
            &std::fs::read(paths.logs.join("agentpane.jsonl")).unwrap()
        )
        .contains("PRIVATE-DIAGNOSTIC-PASSWORD"));
        let local_logs = offline_logs(&paths, 2_000).unwrap();
        assert!(local_logs.iter().any(|event| {
            event["event_code"] == "private-customer-code"
                && event["component"] == "private-component"
                && event["outcome"] == "private-outcome"
        }));
        for id in caller_ids {
            assert!(local_logs.iter().any(|event| {
                event["event_code"] == "human.command.rejected" && event["operation_id"] == id
            }));
        }
        let local_event = local_logs.last().unwrap();
        assert!(local_event["detail"]["cause"]
            .as_str()
            .unwrap()
            .contains("PRIVATE-DIAGNOSTIC-CAUSE"));
        assert_eq!(
            local_event["detail"]["extension"]["arbitrary"],
            "PRIVATE-DIAGNOSTIC-EXTENSION"
        );
        assert_eq!(local_event["detail"]["message"], r#"password="[REDACTED]""#);
        let archive = root.join("exports/diagnostics.zip");
        assert!(!archive.exists());
        diagnostics_export_cli(&paths, &archive).await.unwrap();
        assert_valid_diagnostics_zip(&archive);
        let bytes = std::fs::read(&archive).unwrap();
        let exported = String::from_utf8_lossy(&bytes);
        for sentinel in sentinels.into_iter().chain([
            "CORRUPT-PRIVATE-BYTES",
            "PRIVATE-SEVERITY",
            "PRIVATE-EVENT",
            "PRIVATE-COMPONENT",
            "PRIVATE-OUTCOME",
            "PRIVATE-OPERATION",
            "private-customer-code",
            "private-component",
            "private-outcome",
            "PRIVATE-DIAGNOSTIC-CAUSE",
            "PRIVATE-DIAGNOSTIC-PATH",
            "PRIVATE-DIAGNOSTIC-PASSWORD",
            "PRIVATE-DIAGNOSTIC-EXTENSION",
            "PRIVATE-INVALID-HASH",
        ]) {
            assert!(!exported.contains(sentinel), "leaked {sentinel}");
        }
        assert!(!exported.contains("\"task_access\""));
        assert!(!exported.contains("\"integration_ref\""));
        assert!(exported.contains("human.command.rejected"));
        assert!(exported.contains(&saved_profiles.entity_id));
        assert!(exported.contains(saved_profiles.detail["revision_id"].as_str().unwrap()));
        for (key, id) in [
            ("id", "PRIVATE-CUSTOMER-SECRET"),
            ("operation_id", "PRIVATE-CUSTOMER-SECRET"),
            ("id", FAKE_ALIAS),
            ("operation_id", FAKE_ALIAS),
            ("id", "export-draft"),
            ("id", "export-result"),
            ("id", "export-task"),
            ("id", "export-check"),
            ("id", "export-guidance-recovery"),
            ("attempt_id", "export-guidance-attempt"),
            ("id", "export-session"),
            ("id", "export-run"),
            ("id", "export-suite"),
            ("id", "export-profile-set"),
            ("revision_id", "export-profile-revision"),
            ("id", "export-recipe"),
            ("revision_id", "export-recipe-revision"),
            ("id", "export-schedule"),
            ("id", "export-trip-config"),
            ("id", "export-lane"),
            ("id", "export-integration"),
            ("id", "export-explorer"),
            ("id", "export-cmux-surface"),
            ("id", "export-setup-stop"),
            ("id", "export-capability"),
            ("id", "export-trip-check"),
            ("id", "export-runtime-admission"),
            ("hook_event_id", "export-failure-hook"),
            ("operation_id", "export-diagnostic-operation"),
        ] {
            assert!(
                exported.contains(&format!("\"{key}\": \"{}\"", fixture_alias(id))),
                "omitted {id}"
            );
        }
        assert!(exported.contains("\"exit_code\": 7"));
        assert!(exported.contains("\"status\": \"exited\""));
        assert!(exported.contains("\"status\": \"finished\""));
        assert!(exported.contains("\"status\": \"met\""));
        assert!(exported.contains("\"state\": \"superseded\""));
        assert!(exported.contains(&"d".repeat(64)));
        assert!(exported.contains("diagnostics.corrupt_record"));
        assert!(exported.contains("\"event_code\": \"coordinator.tick\""));
        assert!(exported.contains("\"event_code\": \"service.started\""));
        assert!(exported.contains("\"component\": \"server\""));
        assert!(exported.contains("\"outcome\": \"success\""));
        // Distinct 64-digit hashes for configuration, check, lane, explorer,
        // capability, both selected profiles, runtime profile/scope and execution.
        for number in 1..=10 {
            assert!(
                exported.contains(&format!("{number:064}")),
                "omitted hash {number}"
            );
        }
        assert!(exported.contains("\"status\": \"unmet\""));
        assert!(exported.contains(&"a".repeat(64)));
        assert!(exported.contains("\"byte_offset\": 0"));
        assert!(exported.contains("\"unterminated\": false"));
        assert!(exported.contains("\"surface_state\": \"unknown\""));
        assert!(exported.contains("\"signal_delivery_state\": \"failed\""));

        sink.record(
            "info",
            "backup.started",
            "database_backup",
            "started",
            None,
            serde_json::json!({}),
        )
        .unwrap();
        diagnostics_export_cli(&paths, &archive).await.unwrap();
        assert_valid_diagnostics_zip(&archive);
        let replacement = fs::read(&archive).unwrap();
        assert!(!exported.contains("backup.started"));
        assert!(String::from_utf8_lossy(&replacement).contains("backup.started"));

        let database_name = paths.database.file_name().unwrap().to_str().unwrap();
        let wal = paths.state.join(format!("{database_name}-wal"));
        let wal_link = root.join("wal-hard-link.zip");
        fs::hard_link(&wal, &wal_link).unwrap();
        let error = diagnostics_export_cli(&paths, &wal_link).await.unwrap_err();
        assert!(error
            .to_string()
            .contains("cannot replace a live database file"));
        assert!(same_file(
            &fs::metadata(&wal_link).unwrap(),
            &fs::metadata(&wal).unwrap(),
        ));
        fs::remove_file(wal_link).unwrap();

        drop(store);
        let database_bytes = fs::read(&paths.database).unwrap();
        let directory_alias = root.join("state-alias");
        symlink(&paths.state, &directory_alias).unwrap();
        let hard_link = root.join("database-hard-link.zip");
        fs::hard_link(&paths.database, &hard_link).unwrap();
        for destination in [
            paths.database.clone(),
            directory_alias.join(database_name),
            paths.state.join("../state").join(database_name),
            paths.state.join("missing-parent/..").join(database_name),
            directory_alias.join(database_name.to_ascii_uppercase()),
            hard_link.clone(),
        ] {
            let error = diagnostics_export_cli(&paths, &destination)
                .await
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("cannot replace a live database file"),
                "{destination:?}: {error:#}"
            );
        }
        assert!(!paths.state.join("missing-parent").exists());
        assert!(same_file(
            &fs::metadata(&hard_link).unwrap(),
            &fs::metadata(&paths.database).unwrap(),
        ));
        fs::remove_file(hard_link).unwrap();
        for suffix in ["-wal", "-shm", "-journal"] {
            let name = format!("{database_name}{suffix}");
            let sidecar = paths.state.join(&name);
            assert!(!sidecar.exists());
            for destination in [
                sidecar.clone(),
                directory_alias.join(name.to_ascii_uppercase()),
                directory_alias.join(name.replace('s', "ſ")),
            ] {
                let error = diagnostics_export_cli(&paths, &destination)
                    .await
                    .unwrap_err();
                assert!(
                    error
                        .to_string()
                        .contains("cannot replace a live database file"),
                    "{destination:?}: {error:#}"
                );
                assert!(!destination.exists());
                assert!(!sidecar.exists());
            }
        }
        let journal = paths.state.join(format!("{database_name}-journal"));
        let error = diagnostics_export_cli(&paths, &journal.join("diagnostics.zip"))
            .await
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("cannot replace a live database file"));
        assert!(!journal.exists());

        let final_symlink = root.join("database-symlink.zip");
        symlink(&paths.database, &final_symlink).unwrap();
        diagnostics_export_cli(&paths, &final_symlink)
            .await
            .unwrap();
        assert!(fs::symlink_metadata(&final_symlink).unwrap().is_file());
        assert_valid_diagnostics_zip(&final_symlink);
        assert_eq!(fs::read(&paths.database).unwrap(), database_bytes);
        let reopened = Store::open_current_readonly(&paths.database).unwrap();
        let title: String = reopened
            .lock()
            .unwrap()
            .query_row(
                "SELECT title FROM tasks WHERE id='export-task'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(title, "PRIVATE-TASK-TITLE");
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }
}
