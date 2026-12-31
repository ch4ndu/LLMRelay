use crate::domain::{
    OperationResult, PermissionDecision, PermissionLifetime, PermissionNativeResolutionDto,
    PermissionNativeResolutionKind, PermissionRequestDto, PermissionRuleDto, Provider, RoleContext,
    RoleKind,
};
use crate::providers::codex::structured_writer::{
    TRANSPORT as CODEX_WRITER_TRANSPORT, TRIP_TRANSPORT,
};
use crate::store::Store;
use crate::workflow::task_access::{LimitedAccess, PermissionGrant};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

mod delivery;

use delivery::expire_request;
pub(crate) use delivery::invalidate_schedule_in;
pub use delivery::{
    expire_connection, expire_deadlines, expire_generation, expire_prior_boot, expire_session,
    expire_session_in_transaction, mark_response_delivered, mark_response_delivery_unknown,
    reserve_connection_denial,
};

fn structured_codex_transport(payload: &serde_json::Value) -> bool {
    matches!(
        payload["transport"].as_str(),
        Some(CODEX_WRITER_TRANSPORT | TRIP_TRANSPORT)
    )
}

/// Use the compatibility catalog's resolved profile, including signed mappings.
pub(crate) fn supports_task_access(provider: Provider, profile: &str, single: bool) -> bool {
    match provider {
        Provider::Codex => crate::providers::codex::STRUCTURED_VERSIONS.contains(&profile),
        Provider::Claude if single => crate::providers::claude::uses_guarded_writer_policy(profile),
        Provider::Claude => crate::providers::claude::uses_isolated_trip_policy(profile),
        Provider::Agy => false,
    }
}

// A task grant can answer an exact command in the existing sandbox. It never
// accepts suggested rules, new tool options or requests to expand access.
fn task_access_command(provider: Provider, payload: &serde_json::Value) -> bool {
    let input = &payload["tool_input"];
    if payload["hook_event_name"] != "PermissionRequest"
        || !payload["cwd"].is_string()
        || !payload["requested_access"].is_null()
        || !payload["sandbox_permissions"].is_null()
        || !payload["additional_permissions"].is_null()
        || input["command"]
            .as_str()
            .is_none_or(|command| command.trim().is_empty() || !local_task_script(command))
    {
        return false;
    }
    match provider {
        Provider::Codex => {
            structured_codex_transport(payload)
                && payload["tool_name"] == "exec_command"
                && input["cwd"].is_string()
                && input.as_object().is_some_and(|fields| fields.len() == 2)
        }
        Provider::Claude => {
            payload["tool_name"] == "Bash"
                && input.as_object().is_some_and(|fields| {
                    fields.iter().all(|(key, value)| match key.as_str() {
                        "command" | "cwd" | "description" => value.is_string(),
                        "timeout" => value.is_u64(),
                        "dangerouslyDisableSandbox" | "run_in_background" => {
                            value.as_bool() == Some(false)
                        }
                        _ => false,
                    })
                })
        }
        Provider::Agy => false,
    }
}

fn eligible_task_command(
    actor: &PermissionActor,
    profile: &str,
    payload: &serde_json::Value,
) -> bool {
    supports_task_access(
        actor.provider,
        profile,
        actor.actor == crate::domain::ExecutionActor::SINGLE_AGENT_KEY,
    ) && task_access_command(actor.provider, payload)
}

pub const APPLICATION_DECISION_SECONDS: i64 = 24 * 60 * 60;
pub const PROVIDER_PERMISSION_TIMEOUT_SECONDS: u64 = APPLICATION_DECISION_SECONDS as u64 + 30;
pub const LOCAL_PERMISSION_TIMEOUT_SECONDS: u64 = PROVIDER_PERMISSION_TIMEOUT_SECONDS + 30;
const MAX_INPUT_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub enum BridgeStart {
    Immediate(serde_json::Value),
    Pending { request_id: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct FamilyCandidate {
    executable_kind: String,
    executable_value: String,
    display_family: String,
    canonical_executable: String,
    registered_root: String,
    repository_identity: String,
    worktree_path: String,
    session_preview: serde_json::Value,
    project_preview: serde_json::Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ServiceCheckFamily {
    pub executable_kind: String,
    pub executable_value: String,
    pub display_family: String,
    pub registered_root: String,
    pub repository_identity: String,
    pub worktree_path: String,
    pub preview: serde_json::Value,
}

#[derive(Clone, Debug)]
struct RequestContext {
    native_session_id: String,
    workspace: PathBuf,
    registered_root: PathBuf,
    repository_identity: String,
    policy_fingerprint: String,
}

pub fn provider_response(allow: bool, message: Option<&str>) -> serde_json::Value {
    let mut decision = serde_json::json!({"behavior": if allow { "allow" } else { "deny" }});
    if let Some(message) = message.filter(|message| !message.trim().is_empty()) {
        decision["message"] = serde_json::Value::String(message.to_owned());
    }
    serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "PermissionRequest",
            "decision": decision
        }
    })
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct DecisionRefused(&'static str);

pub fn validate_request_boot(store: &Store, request_id: &str, service_boot_id: &str) -> Result<()> {
    if !request_matches_boot(store, request_id, service_boot_id)? {
        bail!(DecisionRefused(
            "permission request belongs to a prior service boot or is unknown"
        ))
    }
    Ok(())
}

pub(crate) fn request_matches_boot(
    store: &Store,
    request_id: &str,
    service_boot_id: &str,
) -> Result<bool> {
    let connection = store.lock()?;
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM permission_requests WHERE id=?1 AND service_boot_id=?2)",
        params![request_id, service_boot_id],
        |row| row.get(0),
    )?)
}

fn permission_lifecycle_event(
    connection: &Connection,
    request_id: &str,
    event_code: &str,
    detail: serde_json::Value,
    now: &str,
) -> Result<()> {
    connection.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service',?3,'permission_request',?4,?5,?6)",
        params![
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
            event_code,
            request_id,
            detail.to_string(),
            now
        ],
    )?;
    Ok(())
}

/// The bounded, reviewable form of one native permission request.
struct ParsedRequest {
    tool_name: String,
    tool_name_complete: bool,
    raw_input: serde_json::Value,
    raw_bytes: Vec<u8>,
    input_digest: String,
    bounded_input: serde_json::Value,
    requested_access: Option<serde_json::Value>,
    reason: Option<String>,
    invocation_nonce: String,
}

impl ParsedRequest {
    fn from_payload(payload: &serde_json::Value) -> Result<Self> {
        let source_tool_name = payload
            .get("tool_name")
            .and_then(serde_json::Value::as_str)
            .map(str::trim);
        let raw_input = payload
            .get("tool_input")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        let raw_bytes = serde_json::to_vec(&raw_input)?;
        let input_digest = hex::encode(Sha256::digest(&raw_bytes));
        let bounded_input = if raw_bytes.len() <= MAX_INPUT_BYTES {
            raw_input.clone()
        } else {
            serde_json::json!({"omitted":true,"reason":"provider input exceeded 64 KiB","sha256":input_digest})
        };
        let requested_access = payload
            .get("requested_access")
            .or_else(|| payload.get("permission_suggestions"))
            .or_else(|| raw_input.get("sandbox_permissions"))
            .cloned()
            .map(|value| {
                if serde_json::to_vec(&value).is_ok_and(|bytes| bytes.len() <= 8192) {
                    value
                } else {
                    serde_json::json!({
                        "omitted":true,
                        "reason":"provider requested-access field exceeded 8 KiB"
                    })
                }
            });
        let reason = payload
            .get("reason")
            .or_else(|| raw_input.get("reason"))
            .and_then(serde_json::Value::as_str)
            .filter(|value| value.len() <= 8192)
            .map(str::to_owned);
        let invocation_nonce = payload
            .get("hook_invocation_nonce")
            .or_else(|| payload.get("hook_id"))
            .or_else(|| payload.get("invocation_id"))
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.trim().is_empty() && value.len() <= 256)
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        Ok(Self {
            tool_name_complete: source_tool_name
                .is_some_and(|value| !value.is_empty() && value.len() <= 256),
            tool_name: source_tool_name
                .unwrap_or("unknown")
                .chars()
                .take(256)
                .collect(),
            raw_input,
            raw_bytes,
            input_digest,
            bounded_input,
            requested_access,
            reason,
            invocation_nonce,
        })
    }
}

/// The running invocation a native permission request belongs to, resolved
/// from that invocation's own credential. Writers may request action grants;
/// read-only Claude roles may request a one-time grant for specific role commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionActor {
    pub project_id: String,
    pub task_id: String,
    pub attempt_id: String,
    pub session_id: String,
    pub role_generation_id: String,
    pub credential_id: String,
    pub transcript_epoch: String,
    pub provider: Provider,
    /// The stored actor key: a TRIP role name or `single_agent`.
    pub actor: String,
    pub writer: bool,
    pub configuration_revision: i64,
    pub lane_id: String,
    pub permissions: Vec<String>,
}

impl From<&RoleContext> for PermissionActor {
    fn from(context: &RoleContext) -> Self {
        Self {
            project_id: context.project_id.clone(),
            task_id: context.task_id.clone(),
            attempt_id: context.attempt_id.clone(),
            session_id: context.session_id.clone(),
            role_generation_id: context.role_generation_id.clone(),
            credential_id: context.credential_id.clone(),
            transcript_epoch: context.transcript_epoch.clone(),
            provider: context.provider,
            actor: context.role.to_string(),
            writer: context.role == RoleKind::Implementer,
            configuration_revision: context.configuration_revision,
            lane_id: context.lane_id.clone(),
            permissions: context.permissions.clone(),
        }
    }
}

impl PermissionActor {
    pub fn single_agent(
        store: &Store,
        context: &crate::domain::SingleAgentContext,
    ) -> Result<Self> {
        let configuration_revision: i64 = store.lock()?.query_row(
            "SELECT configuration_revision FROM attempts WHERE id=?1",
            params![context.attempt_id],
            |row| row.get(0),
        )?;
        let compiled = crate::provider_compatibility::ExecutionPolicy::for_purpose(
            context.provider,
            context.purpose,
        );
        if compiled.content_hash() != context.policy_hash {
            bail!("The Single agent purpose does not match its authenticated policy")
        }
        Ok(Self {
            project_id: context.project_id.clone(),
            task_id: context.task_id.clone(),
            attempt_id: context.attempt_id.clone(),
            session_id: context.session_id.clone(),
            role_generation_id: context.role_generation_id.clone(),
            credential_id: context.credential_id.clone(),
            transcript_epoch: context.transcript_epoch.clone(),
            provider: context.provider,
            actor: context.purpose.slot().to_owned(),
            writer: compiled.worktree_write && compiled.content_hash() == context.policy_hash,
            configuration_revision,
            lane_id: "default".to_owned(),
            permissions: context.channel_operations.clone(),
        })
    }
}

pub fn begin_request(
    store: &Store,
    context: &RoleContext,
    payload: &serde_json::Value,
    service_boot_id: &str,
    connection_nonce: &str,
) -> Result<BridgeStart> {
    begin_actor_request(
        store,
        &PermissionActor::from(context),
        payload,
        service_boot_id,
        connection_nonce,
    )
}

pub fn begin_actor_request(
    store: &Store,
    context: &PermissionActor,
    payload: &serde_json::Value,
    service_boot_id: &str,
    connection_nonce: &str,
) -> Result<BridgeStart> {
    begin_permission(
        store,
        context,
        payload,
        service_boot_id,
        connection_nonce,
        None,
        None,
    )
}

pub(crate) struct SavedPermissionHook<'a> {
    pub(crate) id: &'a str,
    pub(crate) credential: &'a str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HookTrust {
    Eligible,
    DenialOnly,
}

impl SavedPermissionHook<'_> {
    fn trust(
        &self,
        db: &Connection,
        actor: &PermissionActor,
        payload_json: &str,
    ) -> Result<HookTrust> {
        let (event, superseded): (String, bool) = db
            .query_row(
                "SELECT h.event_name,EXISTS(SELECT 1 FROM hook_events start
                     WHERE start.session_id=h.session_id AND start.provider=h.provider
                       AND start.role_generation_id=h.role_generation_id
                       AND start.event_name='SessionStart'
                       AND start.native_session_id=s.native_session_id AND start.rowid>h.rowid)
                 FROM hook_events h
                 JOIN sessions s ON s.id=h.session_id AND s.role_generation_id=h.role_generation_id
                 JOIN role_credentials c ON c.role_generation_id=h.role_generation_id
                   AND c.id=?7 AND c.token_hash=?8 AND c.revoked_at IS NULL
                 LEFT JOIN resume_invocations ri ON ri.session_id=s.id
                   AND ri.transcript_epoch=s.transcript_epoch
                 WHERE h.id=?1 AND h.session_id=?2 AND h.role_generation_id=?3
                   AND s.transcript_epoch=?4 AND h.provider=?5 AND h.payload_json=?6
                   AND h.rowid>coalesce(ri.hook_event_boundary_rowid,
                                        s.initial_hook_event_boundary_rowid)",
                params![
                    self.id,
                    actor.session_id,
                    actor.role_generation_id,
                    actor.transcript_epoch,
                    actor.provider.to_string(),
                    payload_json,
                    actor.credential_id,
                    crate::auth::hash_secret(self.credential),
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .context("The saved permission hook could not be confirmed")?;
        match event.as_str() {
            "PermissionRequest" if superseded => {
                bail!("The session restarted after this permission request")
            }
            "PermissionRequest" => Ok(HookTrust::Eligible),
            "UntrustedNativeEvent" => Ok(HookTrust::DenialOnly),
            _ => bail!("The saved permission hook has an unexpected classification"),
        }
    }
}

#[derive(Clone, Copy)]
enum RequestOrigin {
    Owned,
    Synchronous,
}

impl RequestOrigin {
    fn as_str(self) -> &'static str {
        match self {
            Self::Owned => "owned",
            Self::Synchronous => "synchronous",
        }
    }
}

// Cancellation can win up to the claim for this transaction. A winning
// commit still needs a join and settlement if the connection disappears.
#[derive(Default)]
struct Effect {
    cancelled: bool,
    claimed: bool,
    inserted: bool,
    reservation: Option<(i64, &'static str)>,
}

struct RequestIdentity {
    actor: PermissionActor,
    hook: Option<String>,
    linked: bool,
    // An untrusted hook can support only a denial.
    denied_payload: Option<String>,
    invocation: String,
    binding: Option<String>,
    digest: String,
    boot: String,
    nonce: String,
    deadline: String,
}

type RegisteredCalls = std::collections::HashMap<String, Weak<PermissionCall>>;

// Only the connection owns registration. A blocked decision cannot keep it alive.
#[derive(Default)]
pub(crate) struct PermissionOwners {
    calls: Mutex<RegisteredCalls>,
}

impl PermissionOwners {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, RegisteredCalls>> {
        self.calls.lock().map_err(|poisoned| {
            drop(poisoned);
            anyhow!("Permission ownership unavailable")
        })
    }

    pub(crate) fn register(&self, call: &Arc<PermissionCall>) -> Result<()> {
        let id = call.id.clone();
        let weak = Arc::downgrade(call);
        {
            let mut calls = self.lock()?;
            if calls.len() < crate::operations::MAX_PERMISSION_SESSIONS {
                if let std::collections::hash_map::Entry::Vacant(slot) = calls.entry(id) {
                    slot.insert(weak);
                    return Ok(());
                }
            }
        }
        bail!("Permission registration unavailable")
    }

    pub(crate) fn remove(&self, call: &Arc<PermissionCall>) {
        let mut calls = self.calls.lock().unwrap_or_else(|error| error.into_inner());
        if calls
            .get(&call.id)
            .is_some_and(|weak| weak.as_ptr() == Arc::as_ptr(call))
        {
            calls.remove(&call.id);
        }
    }

    fn get(&self, id: &str) -> Result<Option<Weak<PermissionCall>>> {
        Ok(self.lock()?.get(id).cloned())
    }
}

pub(crate) struct PermissionCall {
    id: String,
    identity: std::sync::OnceLock<RequestIdentity>,
    effect: std::sync::Mutex<Effect>,
    lost: tokio::sync::Notify,
    draining: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(crate) deadline: std::time::Instant,
    pub(crate) transport: std::time::Instant,
    _lifetime: tokio::sync::OwnedSemaphorePermit,
}

impl PermissionCall {
    fn effect(&self) -> std::sync::MutexGuard<'_, Effect> {
        self.effect.lock().unwrap_or_else(|poisoned| {
            let mut effect = poisoned.into_inner();
            effect.cancelled = true;
            self.lost.notify_waiters();
            effect
        })
    }

    pub(crate) fn new(
        lifetime: tokio::sync::OwnedSemaphorePermit,
        started: std::time::Instant,
        draining: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        let until = |seconds| started + std::time::Duration::from_secs(seconds);
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            identity: Default::default(),
            effect: Default::default(),
            lost: Default::default(),
            draining,
            deadline: until(APPLICATION_DECISION_SECONDS as u64),
            transport: until(PROVIDER_PERMISSION_TIMEOUT_SECONDS)
                .min(until(LOCAL_PERMISSION_TIMEOUT_SECONDS)),
            _lifetime: lifetime,
        }
    }

    pub(crate) fn cancel(&self) {
        self.effect().cancelled = true;
        self.lost.notify_waiters();
    }

    pub(crate) fn current(&self) -> bool {
        !self.effect().cancelled && self.in_time()
    }

    fn in_time(&self) -> bool {
        !self.draining.load(std::sync::atomic::Ordering::SeqCst)
            && std::time::Instant::now() < self.deadline
    }

    fn projected_deadline(
        &self,
        created: chrono::DateTime<Utc>,
        policy: chrono::DateTime<Utc>,
    ) -> Result<chrono::DateTime<Utc>> {
        // Charge any delay between the samples against the remaining budget.
        let wall = Utc::now();
        let sampled = std::time::Instant::now();
        let remaining = self
            .deadline
            .checked_duration_since(sampled)
            .filter(|remaining| !remaining.is_zero())
            .context("Permission request expired before insertion")?;
        let remaining = Duration::from_std(remaining).context("Invalid permission duration")?;
        anyhow::ensure!(
            wall >= created && remaining <= Duration::seconds(APPLICATION_DECISION_SECONDS),
            "Permission request clocks changed"
        );
        let deadline = wall
            .checked_add_signed(remaining)
            .context("Invalid permission deadline")?
            .min(policy);
        anyhow::ensure!(
            deadline > wall && self.current(),
            "Permission request ended"
        );
        Ok(deadline)
    }

    pub(crate) async fn cancelled(&self) {
        let lost = self.lost.notified();
        if self.current() {
            tokio::select! {
                _ = lost => {}
                _ = tokio::time::sleep_until(self.deadline.into()) => {}
            }
        }
    }

    pub(crate) fn start_phase(&self) -> Result<()> {
        let mut effect = self.effect();
        anyhow::ensure!(
            !effect.cancelled && self.in_time(),
            "Permission request ended"
        );
        effect.claimed = false;
        Ok(())
    }

    fn check(call: Option<&Self>) -> Result<()> {
        anyhow::ensure!(call.is_none_or(Self::current), "Permission request ended");
        Ok(())
    }

    fn commit(
        call: Option<&Self>,
        tx: Transaction<'_>,
        reserved: Option<&'static str>,
    ) -> Result<()> {
        if let Some(call) = call {
            let reservation = if let Some(behavior) = reserved {
                let row = call
                    .delivery(&tx)?
                    .context("Missing permission reservation")?;
                anyhow::ensure!(
                    !row.native
                        && row.state == "reserved"
                        && row.behavior.as_deref() == Some(behavior)
                        && (behavior == "deny" || row.deadline > Utc::now().to_rfc3339()),
                    "Permission reservation changed"
                );
                Some((row.revision, behavior))
            } else {
                None
            };
            let mut effect = call.effect();
            anyhow::ensure!(
                !effect.cancelled && !effect.claimed && call.in_time(),
                "Permission request ended before commit"
            );
            effect.claimed = true;
            effect.reservation = reservation;
        }
        tx.commit()?;
        if let Some(call) = call {
            call.effect().inserted = true;
        }
        Ok(())
    }

    pub(crate) fn needs_settlement(&self) -> bool {
        self.identity.get().is_some()
    }
}

fn permission_invocation(
    db: &Connection,
    actor: &PermissionActor,
    credential: Option<&str>,
    request: &RequestContext,
    profile: &str,
) -> Result<String> {
    crate::workflow::require_supported_attempt_execution(db, &actor.attempt_id)?;
    let writer_policy = if actor.actor == crate::domain::ExecutionActor::SINGLE_AGENT_KEY {
        let policy =
            crate::provider_compatibility::ExecutionPolicy::single_agent_writer(actor.provider);
        anyhow::ensure!(
            actor.writer && policy.worktree_write && policy.channel_operations == actor.permissions,
            "The Single agent permission channel changed"
        );
        Some(policy.content_hash())
    } else {
        anyhow::ensure!(
            actor.writer == (actor.actor == "implementer"),
            "The permission actor changed"
        );
        None
    };
    let facts: String = db.query_row(
        "SELECT json_array(p.id,t.id,a.id,s.id,g.id,g.generation,g.authority_generation,
                g.config_revision,g.lane_id,
                c.id,c.permissions_json,s.executable_version,s.capability_identity_json,s.first_use_id,
                s.schedule_occurrence_id,s.schedule_authorization_id,s.launch_config_json,
                s.transcript_epoch,s.native_session_id,s.capability_key,s.provider,g.role,
                e.policy_hash,e.session_contract,e.channel_operations_json,r.profile_revision_id,
                r.admission_id,b.definition_hash,b.scope_hash,a.configuration_revision,
                a.configuration_hash,a.status,t.attention,w.id,w.path,w.policy_json,
                w.repository_identity,p.repository_path,
                (SELECT max(h.rowid) FROM hook_events h WHERE h.session_id=s.id
                   AND h.native_session_id=s.native_session_id AND h.event_name='SessionStart'))
         FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
         JOIN role_credentials c ON c.role_generation_id=g.id
         JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
         JOIN projects p ON p.id=t.project_id JOIN workspaces w ON w.attempt_id=a.id
         LEFT JOIN execution_bindings e ON e.role_generation_id=g.id AND e.attempt_id=a.id
              AND e.actor=g.role AND e.slot_key=g.role
         LEFT JOIN workflow_run_profiles r ON r.attempt_id=a.id AND r.slot_key=e.slot_key
              AND r.policy_hash=e.policy_hash AND r.session_contract=e.session_contract
         LEFT JOIN workflow_run_bindings b ON b.attempt_id=a.id AND b.family='single_agent'
              AND b.definition_state='available'
         WHERE s.id=?1 AND g.id=?2 AND s.transcript_epoch=?3 AND s.status='running'
           AND s.native_session_id=?4 AND s.capability_key=?5 AND s.provider=?6
           AND g.provider=s.provider AND g.role=?7 AND g.lane_id=?8 AND g.status='running'
           AND c.id=?9 AND c.revoked_at IS NULL AND json(c.permissions_json)=json(?10)
           AND a.id=?11 AND a.configuration_revision=?12 AND t.id=?13 AND p.id=?14
           AND w.state='ready' AND w.repository_identity=p.repository_identity
           AND p.repository_identity=?15 AND (?16 IS NULL OR c.token_hash=?16)
           AND (?17 IS NULL OR (e.policy_hash=?17 AND json(e.channel_operations_json)=json(?10)
               AND b.definition_hash IS NOT NULL AND EXISTS(
                   SELECT 1 FROM agent_profile_revisions ar WHERE ar.id=r.profile_revision_id
                     AND ar.purpose='workspace_writer' AND ar.policy_hash=e.policy_hash)))
           AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE id='database-restore-hold'
               AND state='attention_required')",
        params![
            actor.session_id, actor.role_generation_id, actor.transcript_epoch,
            request.native_session_id, request.policy_fingerprint, actor.provider.to_string(),
            actor.actor, actor.lane_id, actor.credential_id, serde_json::to_string(&actor.permissions)?,
            actor.attempt_id, actor.configuration_revision, actor.task_id, actor.project_id,
            request.repository_identity, credential.map(crate::auth::hash_secret), writer_policy,
        ],
        |row| row.get(0),
    ).context("The permission request no longer matches the running session")?;
    let binding = (facts, profile, &request.workspace, &request.registered_root);
    match LimitedAccess::invocation_link(db, &actor.attempt_id)? {
        Some(link) => crate::store::json_hash(&(binding, link)),
        None => crate::store::json_hash(&binding),
    }
}

fn grant_context(db: &Connection, actor: &PermissionActor) -> Result<(bool, i64)> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_access_grants g
           WHERE g.attempt_id=?2 OR g.reserved_attempt=?2
              OR (g.task_id=t.id AND g.state IN ('queued','active'))),t.version
         FROM tasks t WHERE t.id=?1",
        params![actor.task_id, actor.attempt_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?)
}

enum InspectedCommands<'a> {
    Full(Box<PermissionGrant<'a>>),
    Limited(LimitedAccess),
}

impl<'a> InspectedCommands<'a> {
    fn read(db: &Transaction<'_>, store: &Store, attempt: &'a str) -> Result<Self> {
        match LimitedAccess::inspect(db, &store.compatibility_bundles, attempt)? {
            Some(access) => Ok(Self::Limited(access)),
            None => Ok(Self::Full(Box::new(PermissionGrant::read(db, attempt)?))),
        }
    }

    fn current(self, db: &Transaction<'_>, store: &Store, attempt: &str) -> Result<CommandPolicy> {
        match self {
            Self::Full(proof) => Ok(CommandPolicy::Full(proof.current(db)?)),
            Self::Limited(proof) => {
                let current = LimitedAccess::saved(db, &store.compatibility_bundles, attempt)?
                    .context("Task permissions ended")?;
                anyhow::ensure!(
                    current.binding() == proof.binding(),
                    "Task permissions changed"
                );
                Ok(CommandPolicy::Limited(current))
            }
        }
    }
}

// Matching a family inspects the executable and its project. Carry only the
// exact rule from that reader into the grant's write-side recheck.
struct InspectedRule {
    id: String,
    binding: String,
}

impl InspectedRule {
    fn binding(db: &Connection, id: &str) -> Result<Option<String>> {
        Ok(db.query_row(
            "SELECT json_array(id,revision,provider,project_id,role,policy_fingerprint,lifetime,
                 session_id,role_generation_id,native_session_id,worktree_path,registered_root,
                 repository_identity,executable_kind,executable_value,created_at)
             FROM permission_rules WHERE id=?1 AND revoked_at IS NULL",
            [id],
            |row| row.get(0),
        ).optional()?)
    }

    fn read(db: &Connection, id: String) -> Result<Self> {
        let binding = Self::binding(db, &id)?.context("The saved command rule changed")?;
        Ok(Self { id, binding })
    }

    fn current(&self, db: &Connection) -> Result<bool> {
        Ok(Self::binding(db, &self.id)?.as_ref() == Some(&self.binding))
    }
}

enum CommandPolicy {
    Ordinary,
    OneTimeOnly,
    Full(String),
    Limited(LimitedAccess),
}

impl CommandPolicy {
    fn allows_rules(&self) -> bool {
        match self {
            Self::Ordinary => true,
            Self::Limited(access) => access.allows_command_rules(),
            Self::OneTimeOnly | Self::Full(_) => false,
        }
    }

    fn grant(&self) -> Option<(&str, &'static str)> {
        match self {
            Self::Full(id) => Some((id, "Allowed by Full access for this task")),
            Self::Limited(access) => access
                .command_grant()
                .map(|id| (id, "Allowed by this task's agent command permission")),
            Self::Ordinary | Self::OneTimeOnly => None,
        }
    }
}

pub(crate) fn begin_permission(
    store: &Store,
    context: &PermissionActor,
    payload: &serde_json::Value,
    service_boot_id: &str,
    connection_nonce: &str,
    saved_hook: Option<SavedPermissionHook<'_>>,
    call: Option<&PermissionCall>,
) -> Result<BridgeStart> {
    anyhow::ensure!(
        saved_hook.is_none() || call.is_some(),
        "Missing permission owner"
    );
    PermissionCall::check(call)?;
    store.require_execution_unheld("permission requests")?;
    PermissionCall::check(call)?;
    let ParsedRequest {
        tool_name,
        tool_name_complete,
        raw_input,
        raw_bytes,
        input_digest,
        bounded_input,
        requested_access,
        reason,
        invocation_nonce,
    } = ParsedRequest::from_payload(payload)?;
    let mut connection = store.admission_connection()?;
    PermissionCall::check(call)?;
    let reader = connection.transaction()?;
    let payload_json = serde_json::to_string(payload)?;
    let hook_trust = |db: &Connection| {
        saved_hook
            .as_ref()
            .map(|hook| hook.trust(db, context, &payload_json))
            .transpose()
    };
    let trust = hook_trust(&reader)?;
    let role_action = |db: &Connection| {
        role_protocol_action(
            db,
            &context.session_id,
            context.provider,
            &context.actor,
            &tool_name,
            &raw_input,
        )
    };
    let role_protocol_action =
        !context.writer && raw_bytes.len() <= MAX_INPUT_BYTES && role_action(&reader)?;
    let (request_context, task_command, context_error) = if context.writer || role_protocol_action {
        match request_context_in(store, &reader, context, payload) {
            Ok(_) if trust == Some(HookTrust::DenialOnly) => (
                None,
                false,
                Some("The agent's folder and session could not be verified.".to_owned()),
            ),
            Ok((value, eligible, profile)) => (Some((value, profile)), eligible, None),
            Err(error) => (None, false, Some(format!("{error:#}"))),
        }
    } else {
        (None, false, None)
    };
    let request_context = request_context.as_ref();
    let review_error = if !tool_name_complete {
        Some("Provider tool name was missing, empty, or too large to represent exactly".to_owned())
    } else if raw_input.is_null() {
        Some(
            "Provider tool input was missing or null, so the requested action is unknown"
                .to_owned(),
        )
    } else if raw_bytes.len() > MAX_INPUT_BYTES {
        Some(
            "Provider input exceeded 64 KiB and could not be displayed in full for review"
                .to_owned(),
        )
    } else if let Err(error) = validate_exact_action(context.provider, &tool_name, &raw_input) {
        Some(format!("{error:#}"))
    } else if let Some((request_context, _)) = request_context {
        validate_call_cwd(&raw_input, &request_context.workspace)
            .err()
            .map(|error| format!("{error:#}"))
    } else {
        None
    };
    let (family, family_error, mut command_display) = if role_protocol_action {
        (
            None,
            Some(
                "This role command supports Approve once only, without a reusable command family"
                    .to_owned(),
            ),
            command_text(context.provider, &tool_name, &raw_input),
        )
    } else {
        match (request_context, review_error.as_ref()) {
            (Some(_), None) if structured_codex_transport(payload) => (
                None,
                Some(
                    "For this Codex writer, review each command and approve it once or deny it."
                        .to_owned(),
                ),
                command_text(context.provider, &tool_name, &raw_input),
            ),
            (Some((request_context, _)), None) => {
                match classify_family(
                    context.provider,
                    &context.actor,
                    &tool_name,
                    &raw_input,
                    request_context,
                ) {
                    Ok((candidate, display)) => (Some(candidate), None, display),
                    Err(error) => (
                        None,
                        Some(format!("{error:#}")),
                        command_text(context.provider, &tool_name, &raw_input),
                    ),
                }
            }
            (_, Some(error)) => (
                None,
                Some(format!("No approval is available because {error}")),
                None,
            ),
            (None, None) => (
                None,
                Some(format!(
                "Always approve is unavailable because {}",
                context_error.as_deref().unwrap_or(
                    "native session, policy, or managed-worktree identity could not be established"
                )
            )),
                command_text(context.provider, &tool_name, &raw_input),
            ),
        }
    };
    if command_display
        .as_ref()
        .is_some_and(|value| value.len() > MAX_INPUT_BYTES)
    {
        command_display = None;
    }
    let now = Utc::now();
    let policy_deadline = now
        .checked_add_signed(Duration::seconds(APPLICATION_DECISION_SECONDS))
        .context("Invalid permission deadline")?;
    let request_id = call.map_or_else(|| uuid::Uuid::new_v4().to_string(), |call| call.id.clone());
    let actionable = (context.writer || role_protocol_action)
        && request_context.is_some()
        && review_error.is_none();
    let initial_state = if actionable {
        "pending"
    } else {
        "policy_denied"
    };
    let local_only_denial = review_error.as_deref() == Some(LOCAL_TASK_ONLY);
    let initial_reason = if local_only_denial {
        Some(LOCAL_TASK_ONLY.to_owned())
    } else if !context.writer
        && !role_protocol_action
        && context.actor == crate::domain::ExecutionActor::SINGLE_AGENT_KEY
    {
        Some(
            "This Single agent needs the workspace-writer policy before you can approve an action"
                .to_owned(),
        )
    } else if !context.writer && !role_protocol_action {
        Some("Read-only Claude roles can request one-time approval for reports, direct setup context or paged task context. Verified original-folder roles can request a directory listing. A verified Manager can also select checks during planning and submit conformance during checks.".to_owned())
    } else if let Some(error) = context_error {
        Some(format!("Action denied. {error}"))
    } else if let Some(error) = review_error {
        Some(format!("{error}. No action was authorized."))
    } else {
        None
    };
    let native_session_id = request_context
        .map(|(value, _)| value.native_session_id.clone())
        .or_else(|| {
            payload
                .get("session_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let workspace = request_context
        .map(|(value, _)| value.workspace.to_string_lossy().into_owned())
        .unwrap_or_default();
    let policy = request_context
        .map(|(value, _)| value.policy_fingerprint.clone())
        .unwrap_or_default();
    let credential = saved_hook.as_ref().map(|hook| hook.credential);
    let expanded = !payload["requested_access"].is_null()
        || !payload["additional_permissions"].is_null()
        || !payload["sandbox_permissions"].is_null()
        || !raw_input["additional_permissions"].is_null()
        || !raw_input["sandbox_permissions"].is_null();
    let mut inspected_rule = None;
    let inspected = if let Some((request, profile)) = request_context.filter(|_| actionable) {
        let binding = permission_invocation(&reader, context, credential, request, profile)?;
        let (had_grant, version) = grant_context(&reader, context)?;
        // Failed grant evidence can leave a manual request, never a saved-rule match.
        let grant = if had_grant {
            InspectedCommands::read(&reader, store, &context.attempt_id).ok()
        } else {
            None
        };
        if let (Some(InspectedCommands::Limited(access)), Some(candidate)) = (&grant, &family) {
            if !expanded && access.allows_command_rules() {
                inspected_rule = matching_rule(&reader, context, request, candidate)?
                    .map(|id| InspectedRule::read(&reader, id))
                    .transpose()?;
            }
        }
        Some((grant, had_grant, version, binding))
    } else {
        None
    };
    reader.commit()?;
    PermissionCall::check(call)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    PermissionCall::check(call)?;
    anyhow::ensure!(
        hook_trust(&transaction)? == trust,
        "The saved permission hook changed"
    );
    let (commands, invocation) = match inspected {
        Some((grant, had_grant, version, binding)) => {
            let (has_grant, current_version) = grant_context(&transaction, context)?;
            let limited = matches!(grant, Some(InspectedCommands::Limited(_)));
            let commands = match (had_grant, has_grant, version == current_version, grant) {
                (false, false, true, _) => CommandPolicy::Ordinary,
                _ if limited && expanded => CommandPolicy::OneTimeOnly,
                (true, true, true, Some(proof)) => proof
                    .current(&transaction, store, &context.attempt_id)
                    .unwrap_or(CommandPolicy::OneTimeOnly),
                _ => CommandPolicy::OneTimeOnly,
            };
            let (current, eligible, profile) = if limited {
                let (request, _) = request_context.context("Missing permission request")?;
                let profile = crate::providers::require_session_profile(
                    &transaction,
                    &store.compatibility_bundles,
                    &context.session_id,
                    &context.transcript_epoch,
                    context.provider,
                )?;
                let eligible = eligible_task_command(context, &profile, payload);
                (request.clone(), eligible, profile)
            } else {
                let current = request_context_in(store, &transaction, context, payload)?;
                validate_call_cwd(&raw_input, &current.0.workspace)?;
                current
            };
            let fresh =
                permission_invocation(&transaction, context, credential, &current, &profile)?;
            if fresh != binding
                || eligible != task_command
                || (role_protocol_action && !role_action(&transaction)?)
            {
                bail!("The session or workspace changed during the permission request")
            }
            (commands, Some(binding))
        }
        None => (CommandPolicy::Ordinary, None),
    };
    let (family, family_error) = if family.is_some() && !commands.allows_rules() {
        (
            None,
            Some("This task only allows one-time command approvals.".to_owned()),
        )
    } else {
        (family, family_error)
    };
    let family_json = family.as_ref().map(serde_json::to_string).transpose()?;
    PermissionCall::check(call)?;
    let deadline = match call {
        Some(call) => call.projected_deadline(now, policy_deadline)?,
        None => policy_deadline,
    };
    let deadline_text = deadline.to_rfc3339();
    transaction.execute(
        "INSERT INTO permission_requests(id,hook_invocation_nonce,connection_nonce,provider,project_id,task_id,attempt_id,session_id,role_generation_id,role,service_boot_id,native_session_id,cwd,policy_fingerprint,tool_name,input_digest,input_json,requested_access_json,reason,command_display,family_json,family_unavailable_reason,created_at,deadline_at,state,decision_reason,updated_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?23)",
        params![
            request_id,
            invocation_nonce,
            connection_nonce,
            context.provider.to_string(),
            context.project_id,
            context.task_id,
            context.attempt_id,
            context.session_id,
            context.role_generation_id,
            context.actor,
            service_boot_id,
            native_session_id,
            workspace,
            policy,
            tool_name,
            input_digest,
            if local_only_denial { r#"{"omitted":true}"#.to_owned() } else { bounded_input.to_string() },
            requested_access.as_ref().filter(|_| !local_only_denial).map(serde_json::Value::to_string),
            reason.filter(|_| !local_only_denial),
            command_display,
            family_json,
            family_error,
            now.to_rfc3339(),
            deadline_text,
            initial_state,
            initial_reason
        ],
    )?;
    // Freeze the epoch and schedule from persisted execution, not the bridge payload.
    let execution: (String, String, Option<String>, Option<String>) = transaction.query_row(
        "SELECT transcript_epoch,role_generation_id,schedule_occurrence_id,schedule_authorization_id
         FROM sessions WHERE id=?1 AND role_generation_id=?2 AND transcript_epoch=?3",
        params![context.session_id,context.role_generation_id,context.transcript_epoch],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
    )?;
    if !actionable {
        transaction.execute(
            "UPDATE permission_requests SET decision_kind='policy_denied',decision_actor='service_policy',
                    decided_at=?1,delivery_state='reserved',delivery_reserved_at=?1,reserved_behavior='deny',
                    consumed_at=?1 WHERE id=?2",
            params![now.to_rfc3339(), request_id],
        )?;
        permission_lifecycle_event(
            &transaction,
            &request_id,
            "permission.response.reserved",
            serde_json::json!({
                "behavior":"deny",
                "decision_kind":"policy_denied",
                "local_transport_only":true
            }),
            &now.to_rfc3339(),
        )?;
    }
    let link = if actionable {
        link_request_hook(
            &transaction,
            context,
            &request_id,
            payload,
            saved_hook.as_ref().map(|hook| hook.id),
            &now.to_rfc3339(),
        )?
    } else {
        None
    };
    let denied_hook = saved_hook
        .as_ref()
        .filter(|_| trust == Some(HookTrust::DenialOnly))
        .map(|hook| hook.id);
    if let Some(call) = call {
        call.identity
            .set(RequestIdentity {
                actor: context.clone(),
                hook: saved_hook
                    .as_ref()
                    .map(|hook| hook.id.to_owned())
                    .or_else(|| link.as_ref().map(|(id, _)| id.clone())),
                linked: link.is_some(),
                denied_payload: denied_hook.map(|_| payload_json.clone()),
                invocation: invocation_nonce.clone(),
                binding: invocation.clone(),
                digest: input_digest.clone(),
                boot: service_boot_id.to_owned(),
                nonce: connection_nonce.to_owned(),
                deadline: deadline_text,
            })
            .map_err(|_| anyhow!("Permission request already started"))?;
    }
    let mut detail = serde_json::json!({
        "provider":context.provider,
        "role":context.actor,
        "tool_name":tool_name,
        "input_digest":input_digest,
        "request_hook_event_id":link.as_ref().map(|(id, _)| id.as_str()).or(denied_hook),
        "invocation_binding":invocation,
        "transcript_epoch":execution.0,
        "role_generation_id":execution.1,
        "occurrence_id":execution.2,
        "authorization_id":execution.3
    });
    if actionable {
        if let CommandPolicy::Limited(access) = &commands {
            detail["task_access_binding"] = access.binding().into();
            detail["task_access_payload_hash"] = crate::store::json_hash(&payload_json)?.into();
        }
        let origin = if call.is_some() {
            RequestOrigin::Owned
        } else {
            RequestOrigin::Synchronous
        };
        detail["origin"] = origin.as_str().into();
    }
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,actor_id,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'hook',?3,?4,'permission_request',?5,?6,?7)",
        params![
            uuid::Uuid::new_v4().to_string(),
            invocation_nonce,
            context.role_generation_id,
            if actionable {
                "permission.requested"
            } else {
                "permission.policy_denied"
            },
            request_id,
            detail.to_string(),
            now.to_rfc3339()
        ],
    )?;
    if actionable {
        let native = match &link {
            Some((id, Some(start))) => correlate_native(
                &transaction,
                &crate::domain::HookInvocation {
                    project_id: context.project_id.clone(),
                    attempt_id: context.attempt_id.clone(),
                    role_generation_id: context.role_generation_id.clone(),
                    session_id: context.session_id.clone(),
                    credential_id: context.credential_id.clone(),
                    transcript_epoch: context.transcript_epoch.clone(),
                    provider: context.provider,
                },
                id,
                NativeSource::Request {
                    boot: service_boot_id,
                    binding: saved_hook.as_ref().and(invocation.as_deref()),
                },
                payload,
                *start,
                &Utc::now().to_rfc3339(),
            )?,
            _ => NativeOrder::Uncertain,
        };
        if matches!(native, NativeOrder::Resolved(_)) {
            PermissionCall::commit(call, transaction, None)?;
            return Ok(BridgeStart::Pending { request_id });
        }
        let automatic = saved_hook.is_none() || matches!(native, NativeOrder::Open);
        let rule = match (&commands, &family, request_context) {
            (CommandPolicy::Limited(_), Some(_), _) if automatic => match inspected_rule {
                Some(rule) if rule.current(&transaction)? => Some(rule.id),
                _ => None,
            },
            (CommandPolicy::Ordinary, Some(candidate), Some((request, _))) if automatic => {
                matching_rule(&transaction, context, request, candidate)?
            }
            _ => None,
        };
        if let Err(error) = require_allow_in(store, &transaction, &request_id) {
            expire_request(
                &transaction,
                &request_id,
                &format!("{error:#}"),
                &Utc::now().to_rfc3339(),
                None,
            )?;
            PermissionCall::commit(call, transaction, None)?;
            return Ok(BridgeStart::Pending { request_id });
        }
        // Both the grant inspection and project rule matching can outlast the request.
        let now = Utc::now();
        if now >= deadline {
            expire_request(
                &transaction,
                &request_id,
                "Permission request deadline elapsed",
                &now.to_rfc3339(),
                None,
            )?;
        } else if let Some((grant_id, reason)) = commands.grant() {
            if automatic && context.writer && task_command && link.is_some() {
                let changed = transaction.execute(
                    "UPDATE permission_requests SET state='approved_once',decision_kind='task_access',
                       decision_actor='task_access',decision_reason=?3,
                       decided_at=?1,revision=revision+1,updated_at=?1
                     WHERE id=?2 AND state='pending' AND delivery_state='not_reserved'",
                    params![now.to_rfc3339(),request_id,reason],
                )?;
                if changed != 1 {
                    bail!("The command changed before this task could authorize it")
                }
                permission_lifecycle_event(
                    &transaction,
                    &request_id,
                    "permission.task_access.approved",
                    serde_json::json!({"grant_id":grant_id,"input_digest":input_digest,"authorization_reserved":false}),
                    &now.to_rfc3339(),
                )?;
            }
        } else if let Some(rule_id) = rule {
            transaction.execute(
                "UPDATE permission_requests SET state='approved_rule',decision_kind='matching_rule',matching_rule_id=?1,decision_actor='human_rule',decision_reason='matched an active command-family rule you created',decided_at=?2,revision=revision+1,updated_at=?2 WHERE id=?3 AND state='pending'",
                params![rule_id,now.to_rfc3339(),request_id],
            )?;
            transaction.execute(
                "INSERT INTO audit_events(id,operation_id,actor_kind,actor_id,event_code,entity_kind,entity_id,detail_json,created_at)
                 VALUES(?1,?2,'service',?3,'permission.rule.candidate_matched','permission_rule',?4,?5,?6)",
                params![
                    uuid::Uuid::new_v4().to_string(),
                    invocation_nonce,
                    context.role_generation_id,
                    rule_id,
                    serde_json::json!({"permission_request_id":request_id,"input_digest":input_digest,"authorization_reserved":false}).to_string(),
                    now.to_rfc3339()
                ],
            )?;
        }
    }
    PermissionCall::commit(call, transaction, (!actionable).then_some("deny"))?;
    if !actionable {
        Ok(BridgeStart::Immediate(provider_response(
            false,
            initial_reason.as_deref(),
        )))
    } else {
        Ok(BridgeStart::Pending { request_id })
    }
}

/// SQL predicate over alias `pr`: the request awaits an application decision
/// and its native prompt has not been observed answered.
pub(crate) const ACTIONABLE_REQUEST_SQL: &str = "(pr.state='pending' AND NOT EXISTS(
    SELECT 1 FROM permission_native_resolutions native WHERE native.permission_request_id=pr.id))";

/// Links a new request to the PermissionRequest hook the bridge recorded for
/// the same payload in the current invocation, only when exactly one unlinked
/// candidate exists; concurrent identical requests stay unlinked.
fn link_request_hook(
    transaction: &Transaction<'_>,
    context: &PermissionActor,
    request_id: &str,
    payload: &serde_json::Value,
    saved_id: Option<&str>,
    now: &str,
) -> Result<Option<(String, Option<i64>)>> {
    let candidates = {
        let mut statement = transaction.prepare(
            "WITH invocation AS (
                SELECT s.native_session_id,coalesce(ri.hook_event_boundary_rowid,
                       s.initial_hook_event_boundary_rowid) AS boundary
                FROM sessions s LEFT JOIN resume_invocations ri
                  ON ri.session_id=s.id AND ri.transcript_epoch=s.transcript_epoch
                WHERE s.id=?1 AND s.role_generation_id=?2 AND s.transcript_epoch=?3
             ), started AS MATERIALIZED (
                SELECT i.*, (SELECT max(start.rowid) FROM hook_events start
                    WHERE start.session_id=?1 AND start.event_name='SessionStart'
                      AND start.native_session_id=i.native_session_id
                      AND start.rowid>i.boundary) AS first_row FROM invocation i
             )
             SELECT h.id,s.first_row FROM started s CROSS JOIN hook_events h
             WHERE h.session_id=?1 AND h.role_generation_id=?2 AND h.provider=?5
               AND h.event_name='PermissionRequest' AND h.native_session_id=s.native_session_id
               AND h.payload_json=?4 AND h.rowid>coalesce(s.first_row,s.boundary)
               AND NOT EXISTS(SELECT 1 FROM permission_request_hooks link
                              WHERE link.hook_event_id=h.id)
             LIMIT 2",
        )?;
        let rows = statement
            .query_map(
                params![
                    context.session_id,
                    context.role_generation_id,
                    context.transcript_epoch,
                    serde_json::to_string(payload)?,
                    context.provider.to_string(),
                ],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let [(hook_event_id, start)] = candidates.as_slice() else {
        return Ok(None);
    };
    if saved_id.is_some_and(|id| id != hook_event_id.as_str() || start.is_none()) {
        return Ok(None);
    }
    transaction.execute(
        "INSERT INTO permission_request_hooks(permission_request_id,hook_event_id,created_at)
         VALUES(?1,?2,?3)",
        params![request_id, hook_event_id, now],
    )?;
    Ok(Some((hook_event_id.clone(), *start)))
}

/// The action a tool call performs, comparable across its PreToolUse,
/// PermissionRequest and terminal hooks. Codex adds request-only fields such as
/// a description, so whole-input digests differ between those hooks.
fn native_action_key(
    provider: Provider,
    tool_name: &str,
    input: &serde_json::Value,
) -> Option<String> {
    validate_exact_action(provider, tool_name, input).ok()?;
    consistent_command_field(input)
        .ok()
        .flatten()
        .map(serde_json::Value::to_string)
}

struct InvocationToolHook {
    rowid: i64,
    id: String,
    event_name: String,
    tool_use_id: Option<String>,
    action: Option<String>,
    turn: Option<String>,
    scope: Option<(String, String)>,
    delivered_allow: bool,
    resolved_by: Option<String>,
    completion: Option<CommandCompletion>,
}

impl InvocationToolHook {
    fn is_terminal(&self) -> bool {
        PermissionNativeResolutionKind::from_hook_event(&self.event_name).is_some()
    }
}

enum CommandCompletion {
    Reviewed,
    Ordinary,
}

impl CommandCompletion {
    fn from_event(event: &serde_json::Value) -> Option<Self> {
        if event["hook_event_name"] != "PostToolUse" || event.get("tool_input").is_some() {
            return None;
        }
        match event["tool_name"].as_str()? {
            "request_reviewed_command"
                if event["status"] == "completed"
                    && event["success"].is_boolean()
                    && event.get("exit_code") == Some(&serde_json::Value::Null) =>
            {
                Some(Self::Reviewed)
            }
            "exec_command"
                if matches!(event["status"].as_str(), Some("completed" | "failed"))
                    && event.get("success") == Some(&serde_json::Value::Null)
                    && event
                        .get("exit_code")
                        .is_some_and(|v| v.is_i64() || v.is_null()) =>
            {
                Some(Self::Ordinary)
            }
            _ => None,
        }
    }
}

enum NativeOrder {
    Open,
    Resolved(String),
    Uncertain,
}

enum NativeSource<'a> {
    Request {
        boot: &'a str,
        binding: Option<&'a str>,
    },
    Terminal(i64),
}

// Codex starts a reviewed command as exec_command but completes the dynamic
// tool without an action. That post can retire only a previously settled call,
// never answer the current request or disambiguate overlapping starts.
fn reviewed_call(
    hooks: &[InvocationToolHook],
    request_index: usize,
) -> Option<&InvocationToolHook> {
    use std::collections::HashSet;

    let request = &hooks[request_index];
    let history = &hooks[..=request_index];
    // Keep every event for a candidate ID, including a conflicting tool or action.
    let ids = history
        .iter()
        .filter(|h| h.action == request.action)
        .map(|h| h.tool_use_id.as_deref())
        .collect::<Option<HashSet<_>>>()?;
    let mut seen = HashSet::new();
    let mut active: Option<&InvocationToolHook> = None;
    let mut prior: Option<&InvocationToolHook> = None;
    for hook in history {
        if active.is_some()
            && (hook.event_name == "UntrustedNativeEvent" || hook.tool_use_id.is_none())
        {
            return None;
        }
        let Some(id) = hook.tool_use_id.as_deref().filter(|id| ids.contains(id)) else {
            continue;
        };
        let turn = hook.turn.as_deref()?;
        if hook.event_name == "PreToolUse" {
            if active.is_some() || !seen.insert(id) || hook.action != request.action {
                return None;
            }
            active = Some(hook);
            continue;
        }
        let call = active?;
        if call.tool_use_id != hook.tool_use_id || call.turn.as_deref() != Some(turn) {
            return None;
        }
        match hook.event_name.as_str() {
            "PermissionRequest" if prior.is_none() && hook.action == request.action => {
                if hook.scope.as_ref()? != request.scope.as_ref()? {
                    return None;
                }
                if hook.rowid == request.rowid {
                    return Some(call);
                }
                prior = Some(hook);
            }
            _ if hook.is_terminal() => {
                let closed = match (prior.take(), &hook.completion) {
                    (Some(p), Some(CommandCompletion::Reviewed)) => p.delivered_allow,
                    (None, Some(CommandCompletion::Ordinary)) => true,
                    (Some(p), None) => {
                        hook.action == request.action && p.resolved_by.as_ref() == Some(&hook.id)
                    }
                    (None, None) => hook.action == request.action,
                    _ => false,
                };
                if !closed {
                    return None;
                }
                active = None;
            }
            _ => return None,
        }
    }
    None
}

// Only calls already in flight at the request can explain it. Later events
// cannot invalidate or repair the evidence seen by the first terminal.
fn native_call(
    hooks: &[InvocationToolHook],
    request_index: usize,
    structured: bool,
) -> Option<(&InvocationToolHook, Option<&InvocationToolHook>)> {
    let request = &hooks[request_index];
    let call = if structured {
        reviewed_call(hooks, request_index)?
    } else {
        let before = &hooks[..request_index];
        let finished = before
            .iter()
            .filter(|h| h.is_terminal())
            .filter_map(|h| h.tool_use_id.as_deref())
            .collect::<std::collections::HashSet<_>>();
        let mut calls = before.iter().filter(|h| {
            h.event_name == "PreToolUse"
                && h.action == request.action
                && h.tool_use_id
                    .as_deref()
                    .is_none_or(|id| !finished.contains(id))
        });
        let call = calls.next()?;
        let id = call.tool_use_id.as_deref()?;
        if calls.next().is_some()
            || request
                .tool_use_id
                .as_deref()
                .is_some_and(|other| other != id)
        {
            return None;
        }
        call
    };
    let terminal = hooks[request_index + 1..]
        .iter()
        .find(|h| h.is_terminal() && h.tool_use_id == call.tool_use_id);
    let prior = hooks
        .iter()
        .take_while(|h| terminal.is_none_or(|end| h.rowid < end.rowid));
    for hook in prior {
        let duplicate_call = hook.event_name == "PreToolUse"
            && hook.tool_use_id == call.tool_use_id
            && hook.id != call.id;
        let duplicate_request = hook.event_name == "PermissionRequest"
            && (hook.action == request.action
                || (structured && hook.tool_use_id == call.tool_use_id))
            && hook.id != request.id;
        if duplicate_call
            || (hook.rowid > call.rowid
                && (hook.event_name == "UntrustedNativeEvent"
                    || duplicate_request
                    || (structured && hook.tool_use_id.is_none())))
        {
            return None;
        }
    }
    Some((call, terminal))
}

/// Records that an undelivered request's native prompt was answered, proven by
/// the first trusted terminal hook of the exact tool call it asked about. The
/// caller passes only a hook it accepted as trusted in the invocation that
/// began after `invocation_start_rowid`. Nothing is recorded unless exactly one
/// same-action call was in flight when the request's own hook arrived.
pub(crate) fn record_native_resolution(
    transaction: &Transaction<'_>,
    context: &crate::domain::HookInvocation,
    terminal_hook_event_id: &str,
    terminal_rowid: i64,
    payload: &serde_json::Value,
    invocation_start_rowid: i64,
    now: &str,
) -> Result<Option<String>> {
    if payload
        .get("hook_event_name")
        .and_then(serde_json::Value::as_str)
        .and_then(PermissionNativeResolutionKind::from_hook_event)
        .is_none()
    {
        return Ok(None);
    }
    match correlate_native(
        transaction,
        context,
        terminal_hook_event_id,
        NativeSource::Terminal(terminal_rowid),
        payload,
        invocation_start_rowid,
        now,
    )? {
        NativeOrder::Resolved(id) => Ok(Some(id)),
        _ => Ok(None),
    }
}

fn correlate_native(
    transaction: &Transaction<'_>,
    context: &crate::domain::HookInvocation,
    event_id: &str,
    source: NativeSource<'_>,
    payload: &serde_json::Value,
    invocation_start_rowid: i64,
    now: &str,
) -> Result<NativeOrder> {
    let Some(tool_name) = payload["tool_name"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
    else {
        return Ok(NativeOrder::Uncertain);
    };
    let Some(action) = native_action_key(
        context.provider,
        tool_name,
        payload
            .get("tool_input")
            .unwrap_or(&serde_json::Value::Null),
    ) else {
        return Ok(NativeOrder::Uncertain);
    };
    let terminal_rowid = match source {
        NativeSource::Terminal(rowid) => Some(rowid),
        NativeSource::Request { .. } => None,
    };
    let structured = context.provider == Provider::Codex
        && tool_name == "exec_command"
        && structured_codex_transport(payload)
        && !matches!(source, NativeSource::Request { binding: None, .. });
    let hooks = {
        let mut statement = transaction.prepare(
            "SELECT h.rowid,h.id,h.event_name,h.payload_json,pr.service_boot_id,
                    json_extract(a.detail_json,'$.invocation_binding'),
                    pr.delivery_state='delivered' AND pr.reserved_behavior='allow'
                      AND pr.state='approved_once' AND pr.decided_at IS NOT NULL
                      AND pr.delivery_reserved_at IS NOT NULL AND pr.consumed_at IS NOT NULL
                      AND pr.delivered_at IS NOT NULL AND pr.delivery_unknown_at IS NULL
                      AND native.permission_request_id IS NULL,
                    native.resolving_hook_event_id
             FROM hook_events h
             JOIN sessions s ON s.id=h.session_id
             LEFT JOIN permission_request_hooks link ON ?7 AND h.event_name='PermissionRequest'
               AND link.hook_event_id=h.id
             LEFT JOIN permission_requests pr ON pr.id=link.permission_request_id
               AND pr.session_id=h.session_id AND pr.role_generation_id=h.role_generation_id
               AND pr.provider=h.provider AND pr.native_session_id=s.native_session_id
               AND pr.policy_fingerprint=s.capability_key AND pr.tool_name=?5
               AND pr.hook_invocation_nonce=json_extract(h.payload_json,'$.hook_invocation_nonce')
               AND pr.input_json=json_extract(h.payload_json,'$.tool_input')
             LEFT JOIN audit_events a ON a.entity_kind='permission_request' AND a.entity_id=pr.id
               AND a.event_code='permission.requested' AND a.actor_kind='hook'
               AND a.actor_id=h.role_generation_id AND a.operation_id=pr.hook_invocation_nonce
               AND json_extract(a.detail_json,'$.request_hook_event_id')=h.id
               AND json_extract(a.detail_json,'$.input_digest')=pr.input_digest
             LEFT JOIN permission_native_resolutions native ON native.permission_request_id=pr.id
               AND native.request_hook_event_id=h.id AND native.transcript_epoch=s.transcript_epoch
             WHERE h.session_id=?1 AND h.role_generation_id=?2
               AND h.rowid>?3 AND (?4 IS NULL OR h.rowid<=?4) AND h.provider=?6
               AND (h.event_name='UntrustedNativeEvent'
                 OR (h.native_session_id=s.native_session_id
                   AND h.event_name IN ('PreToolUse','PermissionRequest','PostToolUse',
                                        'PostToolUseFailure','PermissionDenied')
                   AND json_valid(h.payload_json)
                   AND (?7 OR json_extract(h.payload_json,'$.tool_name')=?5)))
             ORDER BY h.rowid",
        )?;
        let rows = statement
            .query_map(
                params![
                    context.session_id,
                    context.role_generation_id,
                    invocation_start_rowid,
                    terminal_rowid,
                    tool_name,
                    context.provider.to_string(),
                    structured,
                ],
                |row| {
                    let raw: String = row.get(3)?;
                    let event: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
                    let same_tool = event["tool_name"] == tool_name;
                    let input = &event["tool_input"];
                    let turn = event["turn_id"].as_str().filter(|turn| {
                        structured
                            && !turn.trim().is_empty()
                            && turn.len() <= 256
                            && event["transport"] == payload["transport"]
                            && event["session_id"] == payload["session_id"]
                            && event["cwd"] == payload["cwd"]
                            && event["model"] == crate::providers::codex::structured_writer::MODEL
                            && event["effort"]
                                .as_str()
                                .is_some_and(|v| !v.trim().is_empty())
                            && event["effort"] == payload["effort"]
                            && (event.get("tool_input").is_none()
                                || (input["cwd"] == event["cwd"]
                                    && input["command"].is_string()
                                    && input.as_object().is_some_and(|fields| fields.len() == 2)))
                    });
                    Ok(InvocationToolHook {
                        rowid: row.get(0)?,
                        id: row.get(1)?,
                        event_name: row.get(2)?,
                        tool_use_id: event["tool_use_id"]
                            .as_str()
                            .filter(|id| !id.trim().is_empty())
                            .map(str::to_owned),
                        action: if same_tool {
                            native_action_key(context.provider, tool_name, input)
                        } else {
                            None
                        },
                        turn: turn.map(str::to_owned),
                        scope: row.get::<_, Option<String>>(4)?.zip(row.get(5)?),
                        delivered_allow: row.get::<_, Option<bool>>(6)?.unwrap_or(false),
                        resolved_by: row.get(7)?,
                        completion: CommandCompletion::from_event(&event),
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let request_index = hooks.iter().rposition(|hook| {
        hook.event_name == "PermissionRequest"
            && hook.action.as_deref() == Some(action.as_str())
            && (terminal_rowid.is_some() || hook.id == event_id)
    });
    let Some(index) = request_index else {
        return Ok(NativeOrder::Uncertain);
    };
    let request_hook = &hooks[index];
    if let NativeSource::Request {
        boot,
        binding: Some(binding),
    } = source
    {
        if structured
            && request_hook
                .scope
                .as_ref()
                .is_none_or(|(saved_boot, saved_binding)| {
                    saved_boot != boot || saved_binding != binding
                })
        {
            return Ok(NativeOrder::Uncertain);
        }
    }
    let Some((call, terminal)) = native_call(&hooks, index, structured) else {
        return Ok(NativeOrder::Uncertain);
    };
    let Some(terminal) = terminal else {
        return Ok(NativeOrder::Open);
    };
    if terminal.action != request_hook.action
        || (structured && terminal.turn != call.turn)
        || (terminal_rowid.is_some() && terminal.id != event_id)
    {
        return Ok(NativeOrder::Uncertain);
    }
    let Some(kind) = PermissionNativeResolutionKind::from_hook_event(&terminal.event_name) else {
        return Ok(NativeOrder::Uncertain);
    };
    let terminal_hook_event_id = &terminal.id;
    let Some(tool_use_id) = terminal.tool_use_id.as_deref() else {
        return Ok(NativeOrder::Uncertain);
    };
    // A request already decided in the app but not yet reserved is resolved too,
    // so its bridge is released instead of delivering a second response.
    let request: Option<(String, String)> = transaction
        .query_row(
            "SELECT pr.id,pr.input_json FROM permission_request_hooks link
             JOIN permission_requests pr ON pr.id=link.permission_request_id
             JOIN sessions s ON s.id=pr.session_id
             WHERE link.hook_event_id=?1 AND pr.session_id=?2 AND pr.role_generation_id=?3
               AND pr.provider=?4 AND pr.tool_name=?5
               AND pr.native_session_id=s.native_session_id
               AND pr.policy_fingerprint=s.capability_key
               AND pr.delivery_state IN ('not_reserved','deny_required')
               AND NOT EXISTS(SELECT 1 FROM permission_native_resolutions native
                              WHERE native.permission_request_id=pr.id)",
            params![
                request_hook.id,
                context.session_id,
                context.role_generation_id,
                context.provider.to_string(),
                tool_name
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((request_id, input_json)) = request else {
        return Ok(NativeOrder::Uncertain);
    };
    let requested_action = serde_json::from_str::<serde_json::Value>(&input_json)
        .ok()
        .and_then(|input| native_action_key(context.provider, tool_name, &input));
    if requested_action.as_deref() != Some(action.as_str()) {
        return Ok(NativeOrder::Uncertain);
    }
    let changed = transaction.execute(
        "INSERT INTO permission_native_resolutions(permission_request_id,resolution_kind,
             request_hook_event_id,pre_tool_hook_event_id,resolving_hook_event_id,tool_use_id,
             session_id,role_generation_id,native_session_id,transcript_epoch,resume_invocation_id,
             settings_revision,observed_at)
         SELECT ?1,?2,?3,?4,?5,?6,s.id,rg.id,s.native_session_id,s.transcript_epoch,
                (SELECT ri.id FROM resume_invocations ri
                 WHERE ri.session_id=s.id AND ri.transcript_epoch=s.transcript_epoch),
                rg.config_revision,?7
         FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
         WHERE s.id=?8 AND rg.id=?9 AND s.transcript_epoch=?10",
        params![
            request_id,
            kind.as_str(),
            request_hook.id,
            call.id,
            terminal_hook_event_id,
            tool_use_id,
            now,
            context.session_id,
            context.role_generation_id,
            context.transcript_epoch
        ],
    )?;
    if changed != 1 {
        return Ok(NativeOrder::Uncertain);
    }
    permission_lifecycle_event(
        transaction,
        &request_id,
        "permission.native_resolution.observed",
        serde_json::json!({
            "resolution_kind":kind.as_str(),
            "resolving_hook_event_id":terminal_hook_event_id,
            "request_hook_event_id":request_hook.id,
            "tool_use_id":tool_use_id,
            "application_decision_recorded":false,
            "native_command_execution_proven":false
        }),
        now,
    )?;
    Ok(NativeOrder::Resolved(request_id))
}

/// Ends the bridge wait for a request whose native prompt was answered in the
/// provider. Nothing is reserved or delivered and no decision is recorded; the
/// empty hook output carries no decision for a still-valid local action.
fn release_after_native_resolution(
    transaction: &Transaction<'_>,
    request_id: &str,
    now: &str,
) -> Result<Option<serde_json::Value>> {
    let resolved: Option<(String, String, String, String)> = transaction
        .query_row(
            "SELECT pr.provider,pr.tool_name,pr.input_json,pr.input_digest FROM permission_requests pr
               JOIN permission_native_resolutions native ON native.permission_request_id=pr.id
               WHERE pr.id=?1 AND pr.delivery_state IN ('not_reserved','deny_required')",
            params![request_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((provider, tool, input, digest)) = resolved else {
        return Ok(None);
    };
    if !provider
        .parse::<Provider>()
        .is_ok_and(|provider| validate_stored_action(provider, &tool, &input, &digest).is_ok())
    {
        return Ok(Some(provider_response(false, Some(LOCAL_TASK_ONLY))));
    }
    permission_lifecycle_event(
        transaction,
        request_id,
        "permission.bridge.released_after_native_resolution",
        serde_json::json!({
            "application_decision_recorded":false,
            "response_reserved":false,
            "native_command_execution_proven":false
        }),
        now,
    )?;
    Ok(Some(serde_json::json!({})))
}

/// Releases a waiting bridge once its request was natively resolved; `None`
/// while the request still awaits an application decision.
pub fn native_resolution_bridge_response(
    store: &Store,
    request_id: &str,
) -> Result<Option<serde_json::Value>> {
    native_response(store, request_id, None)
}

pub(crate) fn native_response(
    store: &Store,
    request_id: &str,
    call: Option<&PermissionCall>,
) -> Result<Option<serde_json::Value>> {
    PermissionCall::check(call)?;
    let now = Utc::now().to_rfc3339();
    let mut connection = store.lock()?;
    PermissionCall::check(call)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    PermissionCall::check(call)?;
    let response = release_after_native_resolution(&transaction, request_id, &now)?;
    if response.is_some() {
        PermissionCall::require_native(call, &transaction)?;
    }
    PermissionCall::commit(call, transaction, None)?;
    Ok(response)
}

fn require_allow_in(store: &Store, connection: &Connection, request: &str) -> Result<()> {
    require_no_immediate_control(connection, request)?;
    require_scheduled_allow_in(store, connection, request)?;
    let session: String = connection
        .query_row(
            "SELECT s.id FROM permission_requests pr
         JOIN sessions s ON s.id=pr.session_id AND s.role_generation_id=pr.role_generation_id
         JOIN role_generations g ON g.id=s.role_generation_id AND g.attempt_id=pr.attempt_id
         JOIN attempts a ON a.id=g.attempt_id AND a.task_id=pr.task_id
         JOIN tasks t ON t.id=a.task_id AND t.project_id=pr.project_id
         JOIN workspaces w ON w.attempt_id=a.id AND w.path=pr.cwd
         WHERE pr.id=?1",
            [request],
            |row| row.get(0),
        )
        .context("The permission request no longer matches the task workspace.")?;
    crate::store::require_session_worktree(connection, &session)
}

// Plain `paused` is allowed: cooperative pauses and setup sessions still run in it.
fn require_no_immediate_control(connection: &Connection, request: &str) -> Result<()> {
    let stopping: bool = connection.query_row(
        "SELECT t.attention='pause_requested' OR a.status='cancelled'
            OR EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=a.id
                 AND c.kind IN ('pause_now','cancel')
                 AND c.state NOT IN ('rejected','finished','cancelled','superseded'))
         FROM permission_requests pr JOIN attempts a ON a.id=pr.attempt_id
         JOIN tasks t ON t.id=a.task_id WHERE pr.id=?1",
        [request],
        |row| row.get(0),
    )?;
    anyhow::ensure!(
        !stopping,
        "The task is pausing or was cancelled. No action was authorized."
    );
    Ok(())
}

fn require_scheduled_allow_in(store: &Store, connection: &Connection, request: &str) -> Result<()> {
    let binding: Option<(String, String, String, String, String)> = connection
        .query_row(
            "SELECT f.id,pr.task_id,pr.attempt_id,s.transcript_epoch,pr.role_generation_id
         FROM permission_requests pr JOIN sessions s ON s.id=pr.session_id
         JOIN attempts run ON run.id=pr.attempt_id
         JOIN recipe_schedule_fires f ON f.task_id=run.task_id OR f.id=s.schedule_occurrence_id
         WHERE pr.id=?1 AND f.authorization_id IS NOT NULL",
            [request],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    let Some((occurrence, task, attempt, epoch, generation)) = binding else {
        return Ok(());
    };
    let exact: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM permission_requests pr
         JOIN sessions s ON s.id=pr.session_id AND s.role_generation_id=pr.role_generation_id
         JOIN role_generations g ON g.id=s.role_generation_id AND g.attempt_id=pr.attempt_id
         JOIN attempts run ON run.id=g.attempt_id AND run.task_id=pr.task_id
         JOIN tasks t ON t.id=run.task_id AND t.project_id=pr.project_id
         JOIN recipe_schedule_fires f ON f.id=?2 AND f.task_id=t.id
         JOIN execution_bindings e ON e.role_generation_id=g.id AND e.attempt_id=run.id
           AND e.actor=g.role AND e.slot_key=g.role
         JOIN workflow_run_profiles rp ON rp.attempt_id=run.id AND rp.slot_key=e.slot_key
           AND rp.policy_hash=e.policy_hash AND rp.session_contract=e.session_contract
         WHERE pr.id=?1 AND s.schedule_occurrence_id=f.id AND s.schedule_authorization_id=f.authorization_id
           AND s.status='running' AND g.status NOT IN ('replaced','revoked','exited')
           AND g.role=pr.role AND g.provider=pr.provider AND s.provider=pr.provider
           AND s.native_session_id=pr.native_session_id AND s.capability_key=pr.policy_fingerprint
           AND EXISTS(SELECT 1 FROM audit_events audit WHERE audit.entity_kind='permission_request'
             AND audit.entity_id=pr.id AND audit.event_code='permission.requested'
             AND json_extract(audit.detail_json,'$.transcript_epoch')=s.transcript_epoch
             AND json_extract(audit.detail_json,'$.role_generation_id')=g.id
             AND json_extract(audit.detail_json,'$.occurrence_id')=f.id
             AND json_extract(audit.detail_json,'$.authorization_id')=f.authorization_id)
           AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE id='database-restore-hold' AND state='attention_required'))",
        params![request,occurrence], |row| row.get(0),
    )?;
    if !exact || epoch.is_empty() || generation.is_empty() {
        bail!("Scheduled permission no longer matches its exact execution identity")
    }
    store.require_schedule_permission_clock_in(connection, &occurrence)?;
    crate::recipes::schedule_authority_in(
        connection,
        &store.compatibility_bundles,
        &occurrence,
        &task,
        Some(&attempt),
        false,
        Utc::now(),
    )?;
    store.require_schedule_permission_clock_in(connection, &occurrence)?;
    Ok(())
}

fn request_access_binding(db: &Connection, request: &str) -> Result<Option<String>> {
    Ok(db.query_row(
        "SELECT json_extract(detail_json,'$.task_access_binding') FROM audit_events
         WHERE entity_kind='permission_request' AND entity_id=?1 AND event_code='permission.requested'
           AND json_type(detail_json,'$.task_access_binding') IS NOT NULL",
        [request],
        |row| row.get(0),
    ).optional()?)
}

fn reusable_scope_current(
    db: &Connection,
    store: &Store,
    request: &str,
    inspect: bool,
) -> Result<bool> {
    let (attempt, linked): (String, bool) = db.query_row(
        "SELECT p.attempt_id,EXISTS(SELECT 1 FROM task_access_grants g
          WHERE g.attempt_id=p.attempt_id OR g.reserved_attempt=p.attempt_id
            OR (g.task_id=p.task_id AND g.state IN ('queued','active')))
         FROM permission_requests p WHERE p.id=?1",
        [request],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if let Some(binding) = request_access_binding(db, request)? {
        let proof = if inspect {
            LimitedAccess::inspect(db, &store.compatibility_bundles, &attempt)
        } else {
            LimitedAccess::saved(db, &store.compatibility_bundles, &attempt)
        };
        return Ok(proof.is_ok_and(|current| {
            current
                .is_some_and(|access| access.binding() == binding && access.allows_command_rules())
        }));
    }
    Ok(!linked)
}

fn approved_grant_current(
    db: &Connection,
    request: &str,
    attempt: &str,
    digest: &str,
    limited: Option<&LimitedAccess>,
) -> Result<bool> {
    let grant = if let Some(access) = limited {
        let payload: Option<String> = db
            .query_row(
                "SELECT h.payload_json FROM permission_requests p
             JOIN permission_request_hooks l ON l.permission_request_id=p.id
             JOIN hook_events h ON h.id=l.hook_event_id AND h.event_name='PermissionRequest'
               AND h.session_id=p.session_id AND h.role_generation_id=p.role_generation_id
               AND h.provider=p.provider AND h.native_session_id=p.native_session_id
             WHERE p.id=?1",
                [request],
                |row| row.get(0),
            )
            .optional()?;
        let Some(payload) = payload else {
            return Ok(false);
        };
        let exact: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM audit_events e JOIN permission_request_hooks l
             ON l.permission_request_id=e.entity_id WHERE e.entity_kind='permission_request'
             AND e.entity_id=?1 AND e.event_code='permission.requested'
             AND json_extract(e.detail_json,'$.request_hook_event_id')=l.hook_event_id
             AND json_extract(e.detail_json,'$.task_access_payload_hash')=?2)",
            params![request, crate::store::json_hash(&payload)?],
            |row| row.get(0),
        )?;
        if !exact {
            return Ok(false);
        }
        access.command_grant().map(str::to_owned)
    } else {
        crate::workflow::task_access::grant_id_in(db, attempt)?
    };
    let Some(grant) = grant else {
        return Ok(false);
    };
    Ok(db.query_row(
        "SELECT count(*)=1 AND count(*) FILTER (WHERE actor_kind='service'
             AND json_extract(detail_json,'$.grant_id')=?2
             AND json_extract(detail_json,'$.input_digest')=?3)=1
         FROM audit_events WHERE entity_kind='permission_request' AND entity_id=?1
           AND event_code='permission.task_access.approved'",
        params![request, grant, digest],
        |row| row.get(0),
    )?)
}

struct LimitedDelivery {
    access: LimitedAccess,
    context: RequestContext,
    rule: Option<InspectedRule>,
    family: Option<String>,
    digest: String,
    revision: i64,
}

impl LimitedDelivery {
    fn inspect(
        db: &Transaction<'_>,
        store: &Store,
        request: &str,
        actor: &PermissionActor,
    ) -> Result<Option<Self>> {
        let row = db.query_row(
            "SELECT p.revision,p.native_session_id,p.cwd,p.policy_fingerprint,p.input_json,
                    p.matching_rule_id,p.family_json,w.path,r.repository_path,r.repository_identity
             FROM permission_requests p JOIN workspaces w ON w.attempt_id=p.attempt_id
             JOIN projects r ON r.id=p.project_id JOIN audit_events e ON e.entity_id=p.id
             WHERE p.id=?1 AND p.attempt_id=?2 AND p.delivery_state='not_reserved'
               AND (p.state='approved_rule' OR (p.state='approved_once' AND p.decision_kind='task_access'))
               AND e.entity_kind='permission_request' AND e.event_code='permission.requested'
               AND json_type(e.detail_json,'$.task_access_binding')='text'
               AND NOT EXISTS(SELECT 1 FROM permission_native_resolutions WHERE permission_request_id=p.id)",
            params![request, actor.attempt_id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
                r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?, r.get::<_, String>(7)?, r.get::<_, String>(8)?,
                r.get::<_, String>(9)?)),
        ).optional()?;
        let Some((revision, native, cwd, policy, input, rule, family, workspace, root, identity)) =
            row
        else {
            return Ok(None);
        };
        let Some(access) =
            LimitedAccess::inspect(db, &store.compatibility_bundles, &actor.attempt_id)?
        else {
            return Ok(None);
        };
        let workspace = std::fs::canonicalize(workspace)?;
        if std::fs::canonicalize(cwd)? != workspace
            || crate::workspace::inspect(&workspace)?.identity != identity
        {
            return Ok(None);
        }
        validate_call_cwd(&serde_json::from_str(&input)?, &workspace)?;
        let context = RequestContext {
            native_session_id: native,
            workspace,
            registered_root: std::fs::canonicalize(root)?,
            repository_identity: identity,
            policy_fingerprint: policy,
        };
        let rule = if let Some(id) = rule {
            let candidate =
                serde_json::from_str(family.as_deref().context("Missing command family")?)?;
            if !access.allows_command_rules()
                || !matching_rule_current(
                    db,
                    &id,
                    actor.provider,
                    &actor.actor,
                    &actor.project_id,
                    &actor.attempt_id,
                    &actor.session_id,
                    &actor.role_generation_id,
                    &context,
                    &candidate,
                )?
            {
                return Ok(None);
            }
            Some(InspectedRule::read(db, id)?)
        } else {
            None
        };
        Ok(Some(Self {
            access,
            context,
            rule,
            family,
            digest: hex::encode(Sha256::digest(input.as_bytes())),
            revision,
        }))
    }
}

pub fn consume_ready_response(
    store: &Store,
    request_id: &str,
    service_boot_id: &str,
    connection_nonce: &str,
    credential: &str,
    credential_context: &RoleContext,
) -> Result<Option<serde_json::Value>> {
    consume_actor_response(
        store,
        request_id,
        service_boot_id,
        connection_nonce,
        credential,
        &PermissionActor::from(credential_context),
    )
}

pub fn consume_actor_response(
    store: &Store,
    request_id: &str,
    service_boot_id: &str,
    connection_nonce: &str,
    credential: &str,
    credential_context: &PermissionActor,
) -> Result<Option<serde_json::Value>> {
    consume_permission(
        store,
        request_id,
        service_boot_id,
        connection_nonce,
        credential,
        credential_context,
        None,
    )
}

fn require_approved_profile(provider: Provider, actor: &str, profile: &str) -> Result<()> {
    if provider == Provider::Codex {
        let actor = crate::domain::ExecutionActor::from_key(actor).map_err(anyhow::Error::msg)?;
        if let Some(reason) = crate::providers::codex::task_writer_blocker(profile, actor) {
            bail!(reason)
        }
    }
    Ok(())
}

pub(crate) fn consume_permission(
    store: &Store,
    request_id: &str,
    service_boot_id: &str,
    connection_nonce: &str,
    credential: &str,
    credential_context: &PermissionActor,
    call: Option<&PermissionCall>,
) -> Result<Option<serde_json::Value>> {
    PermissionCall::check(call)?;
    let mut connection = store.admission_connection()?;
    PermissionCall::check(call)?;
    let (was_pending, inspected) = {
        let reader = connection.transaction()?;
        let pending: bool = reader.query_row(
            "SELECT EXISTS(SELECT 1 FROM permission_requests WHERE id=?1 AND state='pending')",
            [request_id],
            |row| row.get(0),
        )?;
        let proof = if pending {
            None
        } else {
            LimitedDelivery::inspect(&reader, store, request_id, credential_context)
                .ok()
                .flatten()
        };
        (pending, proof)
    };
    // Revalidate and reserve the one-shot response in one write transaction.
    // Never retry delivery after an uncertain write to the native hook.
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    PermissionCall::check(call)?;
    let now = Utc::now().to_rfc3339();
    // An application decision made before the native answer was observed is
    // kept as history but never delivered as a second response.
    if let Some(response) = release_after_native_resolution(&transaction, request_id, &now)? {
        PermissionCall::require_native(call, &transaction)?;
        PermissionCall::commit(call, transaction, None)?;
        return Ok(Some(response));
    }
    let credential_permissions: Option<String> = transaction
        .query_row(
            "SELECT permissions_json FROM role_credentials
             WHERE token_hash=?1 AND role_generation_id=?2 AND id=?3 AND revoked_at IS NULL",
            params![
                crate::auth::hash_secret(credential),
                credential_context.role_generation_id,
                credential_context.credential_id,
            ],
            |row| row.get(0),
        )
        .optional()?;
    let credential_current = credential_permissions
        .as_deref()
        .and_then(|permissions| serde_json::from_str::<Vec<String>>(permissions).ok())
        .is_some_and(|permissions| permissions == credential_context.permissions);
    struct ReadyRequest {
        state: String,
        deadline: String,
        boot: String,
        connection: String,
        provider: String,
        project: String,
        task: String,
        attempt: String,
        session: String,
        generation: String,
        role: String,
        native: String,
        cwd: String,
        policy: String,
        matching_rule: Option<String>,
        family_json: Option<String>,
        session_state: String,
        current_native: String,
        current_policy: String,
        delivery_state: String,
        session_provider: String,
        generation_state: String,
        generation_role: String,
        generation_provider: String,
        workspace: String,
        workspace_state: String,
        workspace_identity: String,
        registered_root: String,
        project_identity: String,
        configuration_revision: i64,
        tool_name: String,
        input_json: String,
        input_digest: String,
        task_access: bool,
        revision: i64,
    }
    let row: Option<ReadyRequest> = transaction
        .query_row(
            "SELECT pr.state,pr.deadline_at,pr.service_boot_id,pr.connection_nonce,pr.provider,pr.project_id,pr.task_id,
                    pr.attempt_id,pr.session_id,pr.role_generation_id,pr.role,pr.native_session_id,pr.cwd,pr.policy_fingerprint,
                    pr.matching_rule_id,pr.family_json,s.status,COALESCE(s.native_session_id,''),COALESCE(s.capability_key,''),
                    pr.delivery_state,s.provider,rg.status,rg.role,rg.provider,w.path,w.state,w.repository_identity,p.repository_path,
                    p.repository_identity,a.configuration_revision,pr.tool_name,pr.input_json,pr.input_digest,
                    pr.decision_kind IS 'task_access',pr.revision
             FROM permission_requests pr JOIN sessions s ON s.id=pr.session_id
             JOIN role_generations rg ON rg.id=pr.role_generation_id
             JOIN attempts a ON a.id=pr.attempt_id JOIN tasks t ON t.id=pr.task_id
             JOIN projects p ON p.id=pr.project_id JOIN workspaces w ON w.attempt_id=a.id
             WHERE pr.id=?1 AND rg.id=s.role_generation_id AND rg.attempt_id=a.id
               AND a.task_id=t.id AND t.project_id=p.id",
            params![request_id],
            |row| {
                Ok(ReadyRequest {
                    state: row.get(0)?,
                    deadline: row.get(1)?,
                    boot: row.get(2)?,
                    connection: row.get(3)?,
                    provider: row.get(4)?,
                    project: row.get(5)?,
                    task: row.get(6)?,
                    attempt: row.get(7)?,
                    session: row.get(8)?,
                    generation: row.get(9)?,
                    role: row.get(10)?,
                    native: row.get(11)?,
                    cwd: row.get(12)?,
                    policy: row.get(13)?,
                    matching_rule: row.get(14)?,
                    family_json: row.get(15)?,
                    session_state: row.get(16)?,
                    current_native: row.get(17)?,
                    current_policy: row.get(18)?,
                    delivery_state: row.get(19)?,
                    session_provider: row.get(20)?,
                    generation_state: row.get(21)?,
                    generation_role: row.get(22)?,
                    generation_provider: row.get(23)?,
                    workspace: row.get(24)?,
                    workspace_state: row.get(25)?,
                    workspace_identity: row.get(26)?,
                    registered_root: row.get(27)?,
                    project_identity: row.get(28)?,
                    configuration_revision: row.get(29)?,
                    tool_name: row.get(30)?,
                    input_json: row.get(31)?,
                    input_digest: row.get(32)?,
                    task_access: row.get(33)?,
                    revision: row.get(34)?,
                })
            },
        )
        .optional()?;
    let Some(row) = row else {
        return Ok(Some(provider_response(
            false,
            Some("Permission request authority is no longer current"),
        )));
    };
    if !matches!(
        row.delivery_state.as_str(),
        "not_reserved" | "deny_required"
    ) {
        PermissionCall::commit(call, transaction, None)?;
        return Ok(Some(provider_response(
            false,
            Some("Permission response was already reserved, delivered, or invalidated"),
        )));
    }
    let mut state = row.state.clone();
    let role_protocol_action = if !credential_context.writer
        && row.input_json.len() <= MAX_INPUT_BYTES
        && hex::encode(Sha256::digest(row.input_json.as_bytes())) == row.input_digest
    {
        match serde_json::from_str(&row.input_json) {
            Ok(input) => role_protocol_action(
                &transaction,
                &row.session,
                credential_context.provider,
                &row.role,
                &row.tool_name,
                &input,
            )?,
            Err(_) => false,
        }
    } else {
        false
    };
    let actor_epoch_current: bool = transaction.query_row(
        "SELECT transcript_epoch=?2 FROM sessions WHERE id=?1",
        params![row.session, credential_context.transcript_epoch],
        |row| row.get(0),
    )?;
    let mut invalid = !actor_epoch_current
        || row.delivery_state == "deny_required"
        || !credential_current
        || row.boot != service_boot_id
        || row.connection != connection_nonce
        || !(credential_context.writer || role_protocol_action)
        || (role_protocol_action
            && (state == "approved_rule"
                || row.family_json.is_some()
                || row.matching_rule.is_some()))
        || row.role != credential_context.actor
        || row.generation_role != credential_context.actor
        || row.provider != row.session_provider
        || row.provider != row.generation_provider
        || row.native.is_empty()
        || row.native != row.current_native
        || row.policy.is_empty()
        || row.policy != row.current_policy
        || row.session_state != "running"
        || matches!(row.generation_state.as_str(), "replaced" | "revoked")
        || row.deadline <= now
        || row.project != credential_context.project_id
        || row.task != credential_context.task_id
        || row.attempt != credential_context.attempt_id
        || row.session != credential_context.session_id
        || row.generation != credential_context.role_generation_id
        || row.provider != credential_context.provider.to_string()
        || row.configuration_revision != credential_context.configuration_revision;
    if !invalid
        && matches!(
            state.as_str(),
            "pending" | "approved_once" | "approved_rule"
        )
    {
        if let Err(error) = validate_stored_action(
            credential_context.provider,
            &row.tool_name,
            &row.input_json,
            &row.input_digest,
        ) {
            expire_request(&transaction, request_id, &error.to_string(), &now, None)?;
            invalid = true;
        }
    }
    if !invalid && (row.task_access || state == "approved_rule" || inspected.is_some()) {
        let binding = request_access_binding(&transaction, request_id)?;
        if was_pending && binding.is_some() {
            // A human saved the rule between snapshots. Inspect it on the next
            // pass before reserving any response for this invocation.
            PermissionCall::commit(call, transaction, None)?;
            return Ok(None);
        }
        let current = inspected.as_ref().map(|proof| &proof.access);
        let same = binding.as_deref() == current.map(LimitedAccess::binding)
            && inspected.as_ref().is_none_or(|proof| {
                proof.revision == row.revision
                    && proof.digest == row.input_digest
                    && proof.family == row.family_json
                    && proof.context.native_session_id == row.native
                    && proof.context.policy_fingerprint == row.policy
                    && LimitedAccess::saved(
                        &transaction,
                        &store.compatibility_bundles,
                        &row.attempt,
                    )
                    .is_ok_and(|access| {
                        access.is_some_and(|a| a.binding() == proof.access.binding())
                    })
            });
        let valid = if row.task_access {
            state == "approved_once"
                && credential_context.writer
                && same
                && approved_grant_current(
                    &transaction,
                    request_id,
                    &row.attempt,
                    &row.input_digest,
                    current,
                )?
        } else {
            let (has_grant, _) = grant_context(&transaction, credential_context)?;
            state == "approved_rule"
                && same
                && match current {
                    Some(access) => has_grant && access.allows_command_rules(),
                    None => !has_grant,
                }
        };
        if !valid {
            let reason = if row.task_access && binding.is_none() {
                "Full access no longer covers this task or command"
            } else {
                "Task permissions changed before this command could be delivered"
            };
            expire_request(&transaction, request_id, reason, &now, None)?;
            invalid = true;
        }
    }
    if invalid && state == "pending" {
        state = "expired".to_owned();
        transaction.execute(
            "UPDATE permission_requests SET state='expired',decision_kind='expired',decision_actor='service_policy',
                    decision_reason='request delivery fence changed or deadline elapsed',decided_at=?1,
                    revision=revision+1,updated_at=?1
             WHERE id=?2 AND state='pending' AND delivery_state IN ('not_reserved','deny_required')",
            params![now, request_id],
        )?;
    }
    if state == "pending" {
        PermissionCall::commit(call, transaction, None)?;
        return Ok(None);
    }
    let mut rule_revision = None;
    if matches!(state.as_str(), "approved_once" | "approved_rule") && !invalid {
        let current_request_context = if let Some(proof) = &inspected {
            (row.workspace_state == "ready"
                && row.workspace_identity == row.project_identity
                && proof.context.repository_identity == row.project_identity
                && proof.context.workspace == Path::new(&row.cwd))
            .then(|| proof.context.clone())
        } else {
            let canonical_workspace = canonical_text(Path::new(&row.workspace)).ok();
            let canonical_cwd = canonical_text(Path::new(&row.cwd)).ok();
            let canonical_root = canonical_text(Path::new(&row.registered_root)).ok();
            let inspected_identity = canonical_workspace
                .as_deref()
                .and_then(|workspace| crate::workspace::inspect(Path::new(workspace)).ok())
                .map(|repository| repository.identity);
            match (canonical_workspace.as_ref(), canonical_root.as_ref()) {
                (Some(workspace), Some(root))
                    if canonical_cwd.as_ref() == Some(workspace)
                        && row.workspace_state == "ready"
                        && row.workspace_identity == row.project_identity
                        && inspected_identity.as_ref() == Some(&row.project_identity) =>
                {
                    Some(RequestContext {
                        native_session_id: row.native.clone(),
                        workspace: PathBuf::from(workspace),
                        registered_root: PathBuf::from(root),
                        repository_identity: row.project_identity.clone(),
                        policy_fingerprint: row.policy.clone(),
                    })
                }
                _ => None,
            }
        };
        invalid = current_request_context.is_none();
        if state == "approved_rule" && !invalid {
            invalid = if let Some(proof) = &inspected {
                match &proof.rule {
                    Some(rule) => {
                        row.matching_rule.as_ref() != Some(&rule.id)
                            || !rule.current(&transaction)?
                    }
                    None => true,
                }
            } else {
                match (
                    row.matching_rule.as_deref(),
                    row.family_json.as_deref(),
                    current_request_context.as_ref(),
                ) {
                    (Some(rule_id), Some(family_json), Some(request_context)) => {
                        match serde_json::from_str::<FamilyCandidate>(family_json) {
                            Ok(family) => !matching_rule_current(
                                &transaction,
                                rule_id,
                                credential_context.provider,
                                &credential_context.actor,
                                &credential_context.project_id,
                                &credential_context.attempt_id,
                                &credential_context.session_id,
                                &credential_context.role_generation_id,
                                request_context,
                                &family,
                            )?,
                            Err(_) => true,
                        }
                    }
                    _ => true,
                }
            };
            if !invalid {
                rule_revision = transaction
                    .query_row(
                        "SELECT revision FROM permission_rules WHERE id=?1 AND revoked_at IS NULL",
                        params![row.matching_rule],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?;
                invalid = rule_revision.is_none();
            }
        }
        if invalid {
            transaction.execute(
                "UPDATE permission_requests SET delivery_reason='request delivery fence changed, the saved rule was revoked, or managed-worktree identity changed',updated_at=?1
                 WHERE id=?2 AND delivery_state IN ('not_reserved','deny_required')",
                params![now, request_id],
            )?;
        }
        if let Some(current) = current_request_context.filter(|_| !invalid) {
            let authorized = (|| -> Result<()> {
                if inspected.is_none() {
                    validate_call_cwd(&serde_json::from_str(&row.input_json)?, &current.workspace)?;
                }
                let profile = crate::providers::require_session_profile(
                    &transaction,
                    &store.compatibility_bundles,
                    &row.session,
                    &credential_context.transcript_epoch,
                    credential_context.provider,
                )?;
                let binding = permission_invocation(
                    &transaction,
                    credential_context,
                    Some(credential),
                    &current,
                    &profile,
                )?;
                let exact: bool = transaction.query_row(
                    "SELECT count(*)=1 AND count(*) FILTER (WHERE actor_kind='hook' AND actor_id=?2
                         AND operation_id=(SELECT hook_invocation_nonce FROM permission_requests WHERE id=?1)
                         AND json_extract(detail_json,'$.invocation_binding')=?3
                         AND json_extract(detail_json,'$.tool_name')=?4
                         AND json_extract(detail_json,'$.input_digest')=?5)=1
                     FROM audit_events WHERE entity_kind='permission_request' AND entity_id=?1
                       AND event_code='permission.requested'",
                    params![request_id, row.generation, binding, row.tool_name, row.input_digest],
                    |r| r.get(0),
                )?;
                anyhow::ensure!(exact, "The original permission invocation changed");
                require_allow_in(store, &transaction, request_id)?;
                require_approved_profile(
                    credential_context.provider,
                    &credential_context.actor,
                    &profile,
                )?;
                // Switching branches in the same worktree keeps its repository identity.
                crate::workspace::branch::verify(&transaction, &row.attempt)
            })();
            if let Err(error) = authorized {
                expire_request(&transaction, request_id, &format!("{error:#}"), &now, None)?;
                invalid = true;
            }
        }
    }
    PermissionCall::check(call)?;
    let now = Utc::now().to_rfc3339();
    let allow = matches!(state.as_str(), "approved_once" | "approved_rule")
        && !invalid
        && row.deadline > now;
    let behavior = if allow { "allow" } else { "deny" };
    if allow && state == "approved_rule" {
        let rule_id = row.matching_rule.as_deref().ok_or_else(|| {
            anyhow!("approved reusable-rule response has no matching rule identity")
        })?;
        if transaction.execute(
            "UPDATE permission_rules SET use_count=use_count+1,last_used_at=?1,revision=revision+1
             WHERE id=?2 AND revision=?3 AND revoked_at IS NULL",
            params![now, rule_id, rule_revision],
        )? != 1
        {
            bail!("matching permission rule changed before response reservation")
        }
        transaction.execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             VALUES(?1,?2,'service','permission.rule.authorization_reserved','permission_rule',?3,?4,?5)",
            params![
                uuid::Uuid::new_v4().to_string(),
                uuid::Uuid::new_v4().to_string(),
                rule_id,
                serde_json::json!({
                    "permission_request_id":request_id,
                    "authorization_reserved":true,
                    "local_delivery_pending":true
                }).to_string(),
                now
            ],
        )?;
    }
    if transaction.execute(
        "UPDATE permission_requests SET delivery_state='reserved',delivery_reserved_at=?1,
                reserved_behavior=?2,consumed_at=?1,delivery_reason=CASE WHEN ?2='deny' THEN
                  COALESCE(delivery_reason,'permission was denied, expired, or invalidated') ELSE delivery_reason END,
                revision=revision+1,updated_at=?1
         WHERE id=?3 AND delivery_state IN ('not_reserved','deny_required')",
        params![now, behavior, request_id],
    )? != 1
    {
        bail!("permission response was already reserved")
    }
    permission_lifecycle_event(
        &transaction,
        request_id,
        "permission.response.reserved",
        serde_json::json!({
            "behavior":behavior,
            "one_shot":true,
            "local_delivery_pending":true,
            "native_command_execution_proven":false
        }),
        &now,
    )?;
    PermissionCall::commit(call, transaction, Some(behavior))?;
    Ok(Some(provider_response(
        allow,
        (!allow)
            .then_some("Permission was denied, expired, or invalidated; no action was authorized"),
    )))
}

struct Delivery {
    state: String,
    revision: i64,
    behavior: Option<String>,
    native: bool,
    deadline: String,
}

enum RequestProof<'a> {
    Delivery(&'a RequestIdentity),
    OwnedApproval(&'a RequestIdentity),
    SynchronousApproval,
}

impl PermissionCall {
    fn require_native(call: Option<&Self>, db: &Connection) -> Result<()> {
        if let Some(call) = call {
            anyhow::ensure!(
                call.delivery(db)?.is_some_and(|row| row.native),
                "Native permission identity changed"
            );
        }
        Ok(())
    }

    fn delivery(&self, db: &Connection) -> Result<Option<Delivery>> {
        let key = self.identity.get().context("Missing permission identity")?;
        match Self::read_delivery(db, &self.id, RequestProof::Delivery(key))? {
            None if self.effect().inserted => bail!("Missing permission delivery"),
            row => Ok(row),
        }
    }

    fn read_delivery(
        db: &Connection,
        request: &str,
        proof: RequestProof<'_>,
    ) -> Result<Option<Delivery>> {
        let (key, origin) = match proof {
            RequestProof::Delivery(key) => (Some(key), None),
            RequestProof::OwnedApproval(key) => (Some(key), Some(RequestOrigin::Owned)),
            RequestProof::SynchronousApproval => (None, Some(RequestOrigin::Synchronous)),
        };
        let actor = key.map(|key| &key.actor);
        // Without a registered owner, approval requires an explicit synchronous
        // origin on the unique request audit.
        let row = db.query_row(
            "SELECT p.delivery_state,p.revision,p.reserved_behavior,
                EXISTS(SELECT 1 FROM permission_native_resolutions n WHERE n.permission_request_id=p.id),
                (?17 IS 'synchronous' OR (p.service_boot_id=?2 AND p.connection_nonce=?3 AND p.hook_invocation_nonce=?4
                AND p.input_digest=?5 AND p.session_id=?6 AND p.role_generation_id=?7
                AND p.attempt_id=?8 AND p.task_id=?9 AND p.project_id=?10 AND p.provider=?11 AND p.role=?12
                AND (?13 IS NULL OR EXISTS(SELECT 1 FROM hook_events h WHERE h.id=?13
                    AND h.session_id=p.session_id AND h.role_generation_id=p.role_generation_id
                    AND h.provider=p.provider
                    AND ((?18 IS NULL AND h.event_name='PermissionRequest')
                      OR (h.event_name='UntrustedNativeEvent' AND h.payload_json=?18
                        AND p.state='policy_denied' AND p.reserved_behavior='deny'))))
                AND link.hook_event_id IS ?14
                AND NOT EXISTS(SELECT 1 FROM permission_native_resolutions n
                    WHERE n.permission_request_id=p.id AND n.request_hook_event_id IS NOT ?14)))
                AND (SELECT count(*)=1 AND count(*) FILTER (WHERE actor_kind='hook'
                    AND actor_id=p.role_generation_id AND operation_id=p.hook_invocation_nonce
                    AND json_extract(detail_json,'$.input_digest')=p.input_digest
                    AND json_extract(detail_json,'$.request_hook_event_id') IS
                         CASE WHEN ?17 IS 'synchronous' THEN link.hook_event_id
                              WHEN ?18 IS NOT NULL THEN ?13 ELSE ?14 END
                    AND (?18 IS NULL OR event_code='permission.policy_denied')
                    AND (?17 IS 'synchronous' OR (json_extract(detail_json,'$.transcript_epoch')=?15
                         AND json_extract(detail_json,'$.invocation_binding') IS ?16))
                    AND (?17 IS NULL OR (event_code='permission.requested'
                         AND json_valid(detail_json) AND json_type(detail_json)='object'
                         AND (SELECT count(*)=count(DISTINCT key) FROM json_each(detail_json))
                         AND json_type(detail_json,'$.origin')='text'
                         AND json_extract(detail_json,'$.origin')=?17
                         AND json_extract(detail_json,'$.role_generation_id')=p.role_generation_id
                         AND json_extract(detail_json,'$.role')=p.role
                         AND json_extract(detail_json,'$.provider')=p.provider
                         AND json_extract(detail_json,'$.tool_name')=p.tool_name
                         AND json_type(detail_json,'$.invocation_binding')='text'
                         AND length(json_extract(detail_json,'$.invocation_binding'))=64
                         AND json_extract(detail_json,'$.invocation_binding') NOT GLOB '*[^0-9a-f]*'
                         AND json_type(detail_json,'$.request_hook_event_id') IN ('null','text')
                         AND json_type(detail_json,'$.transcript_epoch')='text'
                         AND json_extract(detail_json,'$.transcript_epoch')=
                             (SELECT transcript_epoch FROM sessions WHERE id=p.session_id
                                AND role_generation_id=p.role_generation_id))))=1
                  FROM audit_events WHERE entity_kind='permission_request' AND entity_id=p.id
                    AND event_code IN ('permission.requested','permission.policy_denied')),p.deadline_at
             FROM permission_requests p LEFT JOIN permission_request_hooks link ON link.permission_request_id=p.id
             WHERE p.id=?1",
            params![
                request, key.map(|k| &k.boot), key.map(|k| &k.nonce), key.map(|k| &k.invocation),
                key.map(|k| &k.digest), actor.map(|a| &a.session_id), actor.map(|a| &a.role_generation_id),
                actor.map(|a| &a.attempt_id), actor.map(|a| &a.task_id), actor.map(|a| &a.project_id),
                actor.map(|a| a.provider.to_string()), actor.map(|a| &a.actor),
                key.and_then(|k| k.hook.as_ref()), key.filter(|k| k.linked).and_then(|k| k.hook.as_ref()),
                actor.map(|a| &a.transcript_epoch), key.and_then(|k| k.binding.as_ref()),
                origin.map(RequestOrigin::as_str), key.and_then(|k| k.denied_payload.as_ref()),
            ],
            |r| Ok((Delivery {
                state: r.get(0)?, revision: r.get(1)?, behavior: r.get(2)?, native: r.get(3)?,
                deadline: r.get(5)?,
            }, r.get::<_, bool>(4)?)),
        ).optional()?;
        match row {
            Some((row, true)) => {
                if let (Some(key), Some(RequestOrigin::Owned)) = (key, origin) {
                    anyhow::ensure!(key.deadline == row.deadline, "Permission deadline changed");
                }
                Ok(Some(row))
            }
            None => Ok(None),
            _ => bail!("Permission delivery identity could not be confirmed"),
        }
    }
}

fn matching_rule_current(
    transaction: &Transaction<'_>,
    rule_id: &str,
    provider: Provider,
    actor: &str,
    project_id: &str,
    attempt_id: &str,
    session_id: &str,
    generation_id: &str,
    request: &RequestContext,
    family: &FamilyCandidate,
) -> Result<bool> {
    let rule: Option<(
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
        String,
        Option<String>,
        String,
        String,
    )> = transaction
        .query_row(
            "SELECT lifetime,session_id,role_generation_id,native_session_id,registered_root,repository_identity,
                    worktree_path,executable_kind,executable_value
             FROM permission_rules
             WHERE id=?1 AND project_id=?2 AND provider=?3 AND role=?4 AND policy_fingerprint=?5
               AND revoked_at IS NULL",
            params![
                rule_id,
                project_id,
                provider.to_string(),
                actor,
                request.policy_fingerprint
            ],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                ))
            },
        )
        .optional()?;
    let Some((lifetime, session, generation, native, root, identity, worktree, kind, executable)) =
        rule
    else {
        return Ok(false);
    };
    if canonical_text(Path::new(&root)).ok().as_deref()
        != Some(request.registered_root.to_string_lossy().as_ref())
        || root != family.registered_root
        || identity != request.repository_identity
        || identity != family.repository_identity
        || kind != family.executable_kind
        || executable != family.executable_value
    {
        return Ok(false);
    }
    let scope_matches = if lifetime == "session" {
        session.as_deref() == Some(session_id)
            && generation.as_deref() == Some(generation_id)
            && native.as_deref() == Some(request.native_session_id.as_str())
            && worktree
                .as_deref()
                .and_then(|path| canonical_text(Path::new(path)).ok())
                .as_deref()
                == Some(request.workspace.to_string_lossy().as_ref())
    } else {
        lifetime == "project"
    };
    Ok(scope_matches
        && project_scope_current(transaction, project_id, attempt_id, request, family)?)
}

#[derive(Debug, thiserror::Error)]
#[error("The approval outcome is unconfirmed. Refresh and check before taking further action.")]
pub(crate) struct ApprovalOutcomeUnknown;

pub(crate) struct ApprovalCommit {
    result: OperationResult,
    hash: String,
    binding: String,
}

#[derive(Clone, Copy)]
enum DecisionBoundary {
    Caller,
    Workflow,
}

fn registered_owner(store: &Store, request: &str) -> Result<Option<Weak<PermissionCall>>> {
    match &store.permission_owners {
        Some(owners) => owners.get(request),
        None => Ok(None),
    }
}

// The owner is released before the slower provider inspection.
fn owned_invocation(store: &Store, request: &str) -> Result<Option<(PermissionActor, String)>> {
    let Some(owner) = registered_owner(store, request)? else {
        return Ok(None);
    };
    let call = owner.upgrade().context("Permission owner unavailable")?;
    let key = call.identity.get().context("Missing permission identity")?;
    let binding = key
        .binding
        .clone()
        .context("Missing permission invocation")?;
    Ok(Some((key.actor.clone(), binding)))
}

// Git is inspected when reusable scope is staged and again before delivery.
fn require_current_invocation(store: &Store, tx: &Transaction<'_>, request: &str) -> Result<()> {
    let Some((actor, binding)) = owned_invocation(store, request)? else {
        return Ok(());
    };
    let (native_session_id, workspace, policy_fingerprint, root, repository_identity): (
        String,
        String,
        String,
        String,
        String,
    ) = tx.query_row(
        "SELECT pr.native_session_id,pr.cwd,pr.policy_fingerprint,p.repository_path,p.repository_identity
         FROM permission_requests pr JOIN projects p ON p.id=pr.project_id WHERE pr.id=?1",
        [request],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
    )?;
    let current = RequestContext {
        native_session_id,
        workspace: PathBuf::from(workspace),
        registered_root: std::fs::canonicalize(root)
            .context("canonicalize registered project root")?,
        repository_identity,
        policy_fingerprint,
    };
    let profile = crate::providers::require_session_profile(
        tx,
        &store.compatibility_bundles,
        &actor.session_id,
        &actor.transcript_epoch,
        actor.provider,
    )?;
    anyhow::ensure!(
        permission_invocation(tx, &actor, None, &current, &profile)? == binding,
        DecisionRefused(
            "The session or task changed before this approval was saved. Refresh and check the request."
        )
    );
    Ok(())
}

fn require_approval_authority(
    tx: &Transaction<'_>,
    request: &str,
    revision: i64,
    owner: Option<Weak<PermissionCall>>,
) -> Result<()> {
    let owner = owner
        .map(|weak| weak.upgrade().context("Permission owner unavailable"))
        .transpose()?;
    let proof = match &owner {
        Some(call) => {
            anyhow::ensure!(call.id == request, "Permission owner changed");
            let key = call.identity.get().context("Missing permission identity")?;
            RequestProof::OwnedApproval(key)
        }
        None => RequestProof::SynchronousApproval,
    };
    let row =
        PermissionCall::read_delivery(tx, request, proof)?.context("Missing permission request")?;
    anyhow::ensure!(
        !row.native
            && row.state == "not_reserved"
            && row.behavior.is_none()
            && row.revision == revision,
        DecisionRefused("Permission request changed before approval")
    );
    let deadline = chrono::DateTime::parse_from_rfc3339(&row.deadline)
        .map_err(|_| anyhow!("Invalid permission deadline"))?
        .with_timezone(&Utc);
    anyhow::ensure!(
        deadline.to_rfc3339() == row.deadline,
        "Invalid permission deadline"
    );
    let current = match owner {
        Some(call) => call.authorize_approval(deadline),
        None => Utc::now() < deadline,
    };
    anyhow::ensure!(
        current,
        DecisionRefused("Permission request ended before approval")
    );
    Ok(())
}

impl PermissionCall {
    // Serialize only the human authorization point with observed cancellation.
    // The connection's commit claim and response reservation belong to its worker.
    fn authorize_approval(&self, deadline: chrono::DateTime<Utc>) -> bool {
        let Ok(effect) = self.effect.lock() else {
            return false;
        };
        let wall = Utc::now();
        let sampled = std::time::Instant::now();
        !effect.cancelled
            && wall < deadline
            && sampled < self.deadline
            && !self.draining.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl ApprovalCommit {
    // Preserve immutable facts. Delivery and subsequent rule use or revocation
    // can advance independently before a failed commit result is reconciled.
    fn binding(db: &Connection, result: &OperationResult) -> Result<String> {
        let rule = result.detail["matching_rule_id"]
            .as_str()
            .context("Missing approval rule")?;
        Ok(db.query_row(
            "SELECT json_array(p.id,p.service_boot_id,p.task_id,p.attempt_id,p.session_id,
                p.role_generation_id,p.native_session_id,p.hook_invocation_nonce,p.connection_nonce,
                p.cwd,p.tool_name,p.input_digest,p.family_json,p.deadline_at,p.decision_reason,
                p.decided_at,r.id,r.provider,r.project_id,r.role,r.lifetime,r.session_id,
                r.role_generation_id,r.native_session_id,r.worktree_path,r.registered_root,
                r.repository_identity,r.executable_kind,r.executable_value,r.display_family,
                r.policy_fingerprint,r.created_at)
             FROM permission_requests p JOIN permission_rules r ON p.matching_rule_id=r.id
             WHERE p.id=?1 AND r.id=?2 AND p.revision>=?3 AND p.state='approved_rule'
               AND p.decision_actor='authenticated_human' AND p.decision_kind='always_approve'
               AND r.created_by='authenticated_human' AND r.created_at=p.decided_at
               AND r.provider=p.provider AND r.project_id=p.project_id AND r.role=p.role
               AND r.policy_fingerprint=p.policy_fingerprint
               AND ((r.lifetime='session' AND r.session_id=p.session_id
                 AND r.role_generation_id=p.role_generation_id AND r.native_session_id=p.native_session_id
                 AND r.worktree_path IS NOT NULL)
                 OR (r.lifetime='project' AND r.session_id IS NULL AND r.role_generation_id IS NULL
                   AND r.native_session_id IS NULL AND r.worktree_path IS NULL))",
            params![result.entity_id, rule, result.version],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn prepare(
        store: &Store,
        tx: &Transaction<'_>,
        command: &crate::domain::HumanCommand,
        result: &OperationResult,
        hash: String,
    ) -> Result<Self> {
        let crate::domain::HumanCommand::DecidePermission {
            operation_id,
            request_id,
            expected_revision,
            lifetime: Some(lifetime),
            decision: PermissionDecision::AlwaysApprove,
            ..
        } = command
        else {
            bail!("Missing reusable approval")
        };
        anyhow::ensure!(
            result.operation_id == *operation_id
                && result.entity_kind == "permission_request"
                && result.entity_id == *request_id
                && result.version == Some(expected_revision + 1)
                && result.state == "approved_rule"
                && result.detail["human_only"] == true,
            "Approval binding changed"
        );
        let candidate = Self {
            result: result.clone(),
            hash,
            binding: Self::binding(tx, result)?,
        };
        require_allow_in(store, tx, request_id)?;
        anyhow::ensure!(
            reusable_scope_current(tx, store, request_id, false)?,
            DecisionRefused("Task permissions changed before this rule was saved.")
        );
        tx.query_row(
            "SELECT 1 FROM permission_requests p JOIN permission_rules r ON r.id=p.matching_rule_id
             WHERE p.id=?1 AND p.revision=?2 AND p.state='approved_rule' AND p.delivery_state='not_reserved'
               AND r.id=?3 AND r.lifetime=?4 AND r.revoked_at IS NULL",
            params![request_id, result.version, result.detail["matching_rule_id"].as_str(), lifetime.to_string()],
            |_| Ok(()),
        )?;
        require_current_invocation(store, tx, request_id)?;
        require_approval_authority(
            tx,
            request_id,
            expected_revision + 1,
            registered_owner(store, request_id)?,
        )?;
        Ok(candidate)
    }

    pub(crate) fn recover(&self, store: &Store) -> Result<OperationResult> {
        let reader = store.independent_reader()?;
        let mut db = reader.lock()?;
        let tx = db.transaction()?;
        let result = &self.result;
        let receipt = Store::operation_receipt_in(
            &tx,
            &result.operation_id,
            "human_control",
            "human_command",
            &self.hash,
        )?;
        let audit: bool = tx.query_row(
            "SELECT count(*)=1 AND coalesce(sum(actor_kind='human' AND actor_id IS NULL
                AND entity_kind='permission_request' AND entity_id=?2 AND new_version=?3
                AND detail_json=?4),0)=1 FROM audit_events
             WHERE operation_id=?1 AND event_code='human.command.applied'",
            params![
                result.operation_id,
                result.entity_id,
                result.version,
                serde_json::to_string(result)?
            ],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            audit
                && receipt == Some(serde_json::to_value(result)?)
                && Self::binding(&tx, result)? == self.binding,
            ApprovalOutcomeUnknown
        );
        tx.commit()?;
        Ok(result.clone())
    }
}

pub fn apply_human_decision(
    store: &Store,
    transaction: &Transaction<'_>,
    operation_id: &str,
    request_id: &str,
    expected_revision: i64,
    decision: PermissionDecision,
    lifetime: Option<PermissionLifetime>,
    reason: &str,
) -> Result<OperationResult> {
    apply_decision(
        store,
        transaction,
        operation_id,
        request_id,
        expected_revision,
        decision,
        lifetime,
        reason,
        DecisionBoundary::Caller,
    )
}

pub(crate) fn stage_reusable_approval(
    store: &Store,
    transaction: &Transaction<'_>,
    operation_id: &str,
    request_id: &str,
    expected_revision: i64,
    lifetime: Option<PermissionLifetime>,
    reason: &str,
) -> Result<OperationResult> {
    apply_decision(
        store,
        transaction,
        operation_id,
        request_id,
        expected_revision,
        PermissionDecision::AlwaysApprove,
        lifetime,
        reason,
        DecisionBoundary::Workflow,
    )
}

fn apply_decision(
    store: &Store,
    transaction: &Transaction<'_>,
    operation_id: &str,
    request_id: &str,
    expected_revision: i64,
    decision: PermissionDecision,
    lifetime: Option<PermissionLifetime>,
    reason: &str,
    boundary: DecisionBoundary,
) -> Result<OperationResult> {
    let held: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE id='database-restore-hold' AND state='attention_required')",
        [],
        |row| row.get(0),
    )?;
    if held {
        bail!(DecisionRefused(
            "permission decisions are disabled by the database restore hold"
        ))
    }
    if reason.len() > 8192 {
        bail!(DecisionRefused(
            "permission decision reason is limited to 8192 characters"
        ))
    }
    let natively_resolved: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM permission_native_resolutions WHERE permission_request_id=?1)",
        params![request_id],
        |row| row.get(0),
    )?;
    if natively_resolved {
        bail!(DecisionRefused(
            "the agent's own prompt for this permission request was already answered in its terminal; no decision was recorded"
        ))
    }
    let now = Utc::now().to_rfc3339();
    let (
        provider,
        project,
        attempt,
        role,
        session,
        generation,
        native,
        registered_root,
        identity,
        worktree,
        policy,
        family_json,
        deadline,
        tool_name,
        input_json,
        input_digest,
    ): (
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        String,
        String,
        String,
        String,
    ) = transaction
        .query_row(
            "SELECT pr.provider,pr.project_id,pr.attempt_id,pr.role,pr.session_id,pr.role_generation_id,pr.native_session_id,p.repository_path,p.repository_identity,pr.cwd,pr.policy_fingerprint,pr.family_json,pr.deadline_at,pr.tool_name,pr.input_json,pr.input_digest
             FROM permission_requests pr JOIN projects p ON p.id=pr.project_id
             JOIN sessions s ON s.id=pr.session_id JOIN role_generations rg ON rg.id=pr.role_generation_id
             JOIN attempts a ON a.id=pr.attempt_id JOIN workspaces w ON w.attempt_id=a.id
             WHERE pr.id=?1 AND pr.revision=?2 AND pr.state='pending'
               AND rg.role=pr.role
               AND rg.id=s.role_generation_id AND rg.status NOT IN ('replaced','revoked')
               AND s.status='running' AND s.native_session_id=pr.native_session_id
               AND s.capability_key=pr.policy_fingerprint AND w.state='ready'
               AND w.repository_identity=p.repository_identity",
            params![request_id, expected_revision],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                    row.get(10)?,
                    row.get(11)?,
                    row.get(12)?,
                    row.get(13)?,
                    row.get(14)?,
                    row.get(15)?,
                ))
            },
        )
        .optional()?
        .ok_or(DecisionRefused(
            "permission request is stale, non-actionable, or already decided",
        ))?;
    if deadline <= now {
        bail!(DecisionRefused("permission request deadline elapsed"))
    }
    let writer = role == "implementer" || (role == "single_agent" && transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM execution_bindings eb
         JOIN workflow_run_profiles rp ON rp.attempt_id=eb.attempt_id AND rp.slot_key=eb.slot_key
         JOIN agent_profile_revisions p ON p.id=rp.profile_revision_id AND p.policy_hash=eb.policy_hash
         WHERE eb.role_generation_id=?1 AND p.purpose='workspace_writer' AND p.authority='workspace_write')",
        [&generation], |row| row.get::<_,bool>(0),
    )?);
    if !writer {
        let provider_kind: Provider = provider.parse().map_err(|error: String| anyhow!(error))?;
        let exact_input: serde_json::Value = serde_json::from_str(&input_json)
            .context("permission request no longer contains its exact structured action")?;
        if input_json.len() > MAX_INPUT_BYTES
            || hex::encode(Sha256::digest(input_json.as_bytes())) != input_digest
            || !role_protocol_action(
                transaction,
                &session,
                provider_kind,
                &role,
                &tool_name,
                &exact_input,
            )?
        {
            bail!(DecisionRefused(
                "This is not the exact read-only role report, context request, directory listing, check selection or conformance submission authorized for one-time review."
            ))
        }
        if decision == PermissionDecision::AlwaysApprove {
            bail!(DecisionRefused(
                "this request has no safely reusable command family; role commands support Approve once only"
            ))
        }
    }
    if decision != PermissionDecision::Deny {
        require_allow_in(store, transaction, request_id)?;
        // Reusable approval makes this check in ApprovalCommit::prepare.
        if decision == PermissionDecision::ApproveOnce {
            require_current_invocation(store, transaction, request_id)?;
        }
        let provider_kind: Provider = provider.parse().map_err(|error: String| anyhow!(error))?;
        validate_stored_action(provider_kind, &tool_name, &input_json, &input_digest)?;
    }
    let next_state = match decision {
        PermissionDecision::Deny => "denied",
        PermissionDecision::ApproveOnce => "approved_once",
        PermissionDecision::AlwaysApprove => "approved_rule",
    };
    let mut rule_id = None;
    if decision == PermissionDecision::AlwaysApprove {
        let lifetime = lifetime.ok_or(DecisionRefused(
            "Always approve requires Session or Project lifetime",
        ))?;
        let family: FamilyCandidate = serde_json::from_str(family_json.as_deref().ok_or(
            DecisionRefused("this request has no safely reusable command family"),
        )?)?;
        if !reusable_scope_current(transaction, store, request_id, false)? {
            bail!(DecisionRefused(
                "Task permissions changed before this rule was saved."
            ))
        }
        if family.registered_root != canonical_text(Path::new(&registered_root))?
            || family.repository_identity != identity
            || family.worktree_path != canonical_text(Path::new(&worktree))?
        {
            bail!(DecisionRefused(
                "permission scope preview no longer matches the registered project or worktree"
            ))
        }
        let current = RequestContext {
            native_session_id: native.clone(),
            workspace: PathBuf::from(&family.worktree_path),
            registered_root: PathBuf::from(&family.registered_root),
            repository_identity: family.repository_identity.clone(),
            policy_fingerprint: policy.clone(),
        };
        if !project_scope_current(transaction, &project, &attempt, &current, &family)? {
            bail!(DecisionRefused(
                "permission command family or managed-worktree identity changed before approval"
            ))
        }
        // Only the workflow owns the later ApprovalCommit::prepare boundary.
        if matches!(boundary, DecisionBoundary::Caller) {
            anyhow::ensure!(
                registered_owner(store, request_id)?.is_none(),
                "This approval requires the service"
            );
            require_approval_authority(transaction, request_id, expected_revision, None)?;
        }
        let id = uuid::Uuid::new_v4().to_string();
        transaction.execute(
            "INSERT INTO permission_rules(id,provider,project_id,role,lifetime,session_id,role_generation_id,native_session_id,registered_root,repository_identity,worktree_path,executable_kind,executable_value,display_family,policy_fingerprint,created_by,created_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,'authenticated_human',?16)",
            params![
                id,
                provider,
                project,
                role,
                lifetime.to_string(),
                (lifetime == PermissionLifetime::Session).then_some(session.as_str()),
                (lifetime == PermissionLifetime::Session).then_some(generation.as_str()),
                (lifetime == PermissionLifetime::Session).then_some(native.as_str()),
                family.registered_root,
                family.repository_identity,
                (lifetime == PermissionLifetime::Session)
                    .then_some(family.worktree_path.as_str()),
                family.executable_kind,
                family.executable_value,
                family.display_family,
                policy,
                now
            ],
        )?;
        rule_id = Some(id);
    } else if lifetime.is_some() {
        bail!(DecisionRefused("lifetime applies only to Always approve"))
    }
    if decision == PermissionDecision::ApproveOnce {
        require_approval_authority(
            transaction,
            request_id,
            expected_revision,
            registered_owner(store, request_id)?,
        )?;
    }
    if transaction.execute(
        "UPDATE permission_requests SET state=?1,decision_kind=?2,decision_actor='authenticated_human',decision_reason=?3,matching_rule_id=?4,decided_at=?5,revision=revision+1,updated_at=?5
         WHERE id=?6 AND revision=?7 AND state='pending' AND delivery_state='not_reserved'",
        params![
            next_state,
            match decision {
                PermissionDecision::Deny => "deny",
                PermissionDecision::ApproveOnce => "approve_once",
                PermissionDecision::AlwaysApprove => "always_approve",
            },
            reason,
            rule_id,
            now,
            request_id,
            expected_revision
        ],
    )? != 1
    {
        bail!(DecisionRefused(
            "permission request changed while the decision was applied"
        ))
    }
    Ok(OperationResult {
        operation_id: operation_id.to_owned(),
        entity_kind: "permission_request".to_owned(),
        entity_id: request_id.to_owned(),
        version: Some(expected_revision + 1),
        state: next_state.to_owned(),
        detail: serde_json::json!({"matching_rule_id":rule_id,"human_only":true}),
    })
}

pub fn revoke_rule(
    transaction: &Transaction<'_>,
    operation_id: &str,
    rule_id: &str,
    expected_revision: i64,
    reason: &str,
) -> Result<OperationResult> {
    if reason.len() > 8192 {
        bail!("revocation reason is limited to 8192 characters")
    }
    let now = Utc::now().to_rfc3339();
    if transaction.execute(
        "UPDATE permission_rules SET revoked_at=?1,revoked_by='authenticated_human',revoke_reason=?2,revision=revision+1
         WHERE id=?3 AND revision=?4 AND revoked_at IS NULL",
        params![now, reason, rule_id, expected_revision],
    )? != 1
    {
        bail!("permission rule is stale, unknown, or already revoked")
    }
    Ok(OperationResult {
        operation_id: operation_id.to_owned(),
        entity_kind: "permission_rule".to_owned(),
        entity_id: rule_id.to_owned(),
        version: Some(expected_revision + 1),
        state: "revoked".to_owned(),
        detail: serde_json::json!({
            "future_decisions_only":true,
            "already_dispatched_actions_cannot_be_undone":true
        }),
    })
}

#[derive(Serialize)]
pub(crate) struct PermissionScope<'a> {
    pub session_id: &'a str,
    pub project_id: &'a str,
    pub live: bool,
    pub runtime_task_matches: bool,
}

#[derive(Serialize)]
pub(crate) struct PermissionCoverage {
    transcript_epoch: String,
    pub actionable_count: Option<i64>,
    pub pending_delivery_count: Option<i64>,
    unverified_ids: Vec<String>,
}

#[derive(Default)]
pub(crate) struct PermissionSelection {
    ids: Vec<String>,
    pub coverage: std::collections::HashMap<String, PermissionCoverage>,
    pub verified_decisions: std::collections::HashSet<String>,
}

// Only the detailed desktop snapshot supplies these projected owners. A
// session kept for history or recovery does not establish a current run.
pub(crate) fn select_permissions(
    connection: &Connection,
    scopes: &[PermissionScope<'_>],
) -> Result<PermissionSelection> {
    let sql = format!(
        "WITH runs AS MATERIALIZED (
           SELECT s.id,s.role_generation_id,s.transcript_epoch,s.resume_count,s.native_session_id,
                  s.provider,s.schedule_occurrence_id,s.schedule_authorization_id,g.role,
                  a.id AS attempt_id,t.id AS task_id,t.project_id,a.setup_operation_id IS NOT NULL AS setup,
                  json_extract(owner.value,'$.runtime_task_matches') AS runtime_task_matches,
                  json_extract(owner.value,'$.live') AND g.provider=s.provider
                    AND t.project_id=json_extract(owner.value,'$.project_id')
                    AND CASE
                      WHEN g.role IN ('single_agent','single_agent_reviewer') THEN EXISTS(
                        SELECT 1 FROM execution_bindings e WHERE e.role_generation_id=g.id
                          AND e.attempt_id=a.id AND e.actor=g.role AND e.slot_key=g.role)
                      WHEN g.role='implementer' AND g.lane_id!='default' THEN EXISTS(
                        SELECT 1 FROM lane_generations l JOIN implementation_lanes i ON i.id=l.lane_id
                        WHERE l.lane_id=g.lane_id AND i.attempt_id=a.id AND l.effective_generation_id=g.id)
                      ELSE EXISTS(SELECT 1 FROM role_settings rs WHERE rs.task_id=t.id AND rs.role=g.role
                        AND rs.revision=g.config_revision AND rs.effective_generation_id=g.id)
                    END AS live
           FROM json_each(?1) owner JOIN sessions s ON s.id=json_extract(owner.value,'$.session_id')
           JOIN role_generations g ON g.id=s.role_generation_id
           JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
           WHERE NOT EXISTS(SELECT 1 FROM sessions later
               WHERE later.role_generation_id=g.id AND later.rowid>s.rowid)
         ), resumes AS (
           SELECT r.id,i.prior_transcript_epoch,i.transcript_epoch,i.state
           FROM runs r JOIN resume_invocations current ON current.session_id=r.id
             AND current.resume_ordinal=r.resume_count AND current.transcript_epoch=r.transcript_epoch
             AND current.state='running'
           JOIN resume_invocations i ON i.session_id=r.id AND i.resume_ordinal BETWEEN 1 AND r.resume_count
         ), prior_epochs AS (
           SELECT id,prior_transcript_epoch AS epoch FROM resumes
           UNION
           SELECT id,transcript_epoch FROM resumes WHERE state='exited'
         ), origins AS MATERIALIZED (
           SELECT pr.id,CASE WHEN count(*)!=1 OR NOT json_valid(a.detail_json) THEN NULL
             WHEN a.actor_kind='hook' AND a.actor_id=r.role_generation_id
               AND a.operation_id=pr.hook_invocation_nonce AND length(trim(a.operation_id))>0
               AND pr.project_id=r.project_id AND pr.role=r.role AND pr.provider=r.provider
               AND json_type(a.detail_json)='object'
               AND (SELECT count(*)=count(DISTINCT key) FROM json_each(a.detail_json))
               AND json_type(a.detail_json,'$.transcript_epoch')='text'
               AND length(trim(json_extract(a.detail_json,'$.transcript_epoch')))>0
               AND json_type(a.detail_json,'$.role_generation_id')='text'
               AND json_extract(a.detail_json,'$.role_generation_id')=pr.role_generation_id
               AND json_type(a.detail_json,'$.provider')='text'
               AND json_extract(a.detail_json,'$.provider')=pr.provider
               AND json_type(a.detail_json,'$.role')='text'
               AND json_extract(a.detail_json,'$.role')=pr.role
               AND json_type(a.detail_json,'$.tool_name')='text'
               AND json_extract(a.detail_json,'$.tool_name')=pr.tool_name
               AND json_type(a.detail_json,'$.input_digest')='text'
               AND json_extract(a.detail_json,'$.input_digest')=pr.input_digest AND length(pr.input_digest)>0
               AND json_extract(a.detail_json,'$.occurrence_id') IS r.schedule_occurrence_id
               AND json_extract(a.detail_json,'$.authorization_id') IS r.schedule_authorization_id
               AND json_type(a.detail_json,'$.request_hook_event_id') IN ('text','null')
               AND CASE a.event_code
                 WHEN 'permission.requested' THEN pr.state!='policy_denied'
                   AND json_extract(a.detail_json,'$.origin') IN ('owned','synchronous')
                   AND json_type(a.detail_json,'$.invocation_binding')='text'
                   AND length(json_extract(a.detail_json,'$.invocation_binding'))=64
                   AND json_extract(a.detail_json,'$.invocation_binding') NOT GLOB '*[^0-9a-f]*'
                   AND json_extract(a.detail_json,'$.request_hook_event_id') IS link.hook_event_id
                   AND (link.hook_event_id IS NULL OR h.event_name='PermissionRequest')
                 WHEN 'permission.policy_denied' THEN pr.state='policy_denied'
                   AND json_type(a.detail_json,'$.origin') IS NULL
                   AND json_type(a.detail_json,'$.invocation_binding')='null'
                   AND link.hook_event_id IS NULL
                   AND (json_type(a.detail_json,'$.request_hook_event_id')='null' OR h.event_name='UntrustedNativeEvent')
               END
             THEN json_extract(a.detail_json,'$.transcript_epoch') END AS epoch
           FROM runs r JOIN permission_requests pr ON pr.session_id=r.id
             AND pr.role_generation_id=r.role_generation_id AND pr.task_id=r.task_id AND pr.attempt_id=r.attempt_id
           JOIN audit_events a ON a.entity_kind='permission_request' AND a.entity_id=pr.id
             AND a.event_code IN ('permission.requested','permission.policy_denied')
           LEFT JOIN permission_request_hooks link ON link.permission_request_id=pr.id
           LEFT JOIN hook_events h ON h.id=CASE WHEN json_valid(a.detail_json)
               THEN json_extract(a.detail_json,'$.request_hook_event_id') END
             AND h.session_id=r.id AND h.role_generation_id=r.role_generation_id AND h.provider=r.provider
           GROUP BY pr.id
         ), candidates AS MATERIALIZED (
           SELECT pr.id,pr.created_at,r.id AS session_id,r.setup,r.live,{actionable} AS decision,
                  pr.state!='pending' AND native.permission_request_id IS NULL
                    AND pr.delivery_state IN ('not_reserved','reserved','unknown','deny_required') AS delivery,
                  r.live AND o.epoch IS r.transcript_epoch AND (pr.state!='pending'
                    OR (r.runtime_task_matches AND length(trim(pr.native_session_id))>0
                        AND pr.native_session_id IS r.native_session_id)) AS verified
           FROM runs r JOIN permission_requests pr ON pr.session_id=r.id
             AND pr.role_generation_id=r.role_generation_id AND pr.task_id=r.task_id AND pr.attempt_id=r.attempt_id
           LEFT JOIN origins o ON o.id=pr.id
           LEFT JOIN permission_native_resolutions native ON native.permission_request_id=pr.id
           LEFT JOIN prior_epochs old ON old.id=r.id AND old.epoch=o.epoch AND old.epoch!=r.transcript_epoch
           WHERE old.id IS NULL
         ), decisions AS (
           SELECT id,session_id,verified,created_at FROM candidates WHERE decision
           UNION ALL
           SELECT pr.id,NULL,0,pr.created_at FROM permission_requests pr
           WHERE {actionable} AND pr.id IN (SELECT source_id FROM attention_observations
             WHERE state='open' AND kind='permission_on_exited_session')
             AND pr.session_id NOT IN (SELECT id FROM runs)
           ORDER BY created_at DESC,id DESC LIMIT 2049
         ), pending AS (
           SELECT id,session_id,verified,created_at,
             row_number() OVER (PARTITION BY session_id ORDER BY created_at DESC,id DESC)<=1+setup AS required
           FROM candidates WHERE delivery AND live
         ), receipts AS (
           SELECT id,session_id,verified,created_at,CASE WHEN required THEN 0 ELSE 1 END AS priority FROM pending
           UNION ALL
           SELECT id,session_id,verified,created_at,2 FROM candidates
           WHERE NOT decision AND (NOT live OR (NOT delivery AND verified))
           UNION ALL
           SELECT pr.id,NULL,0,pr.created_at,2 FROM permission_requests pr
           WHERE pr.session_id NOT IN (SELECT id FROM runs) AND NOT {actionable}
           ORDER BY priority,created_at DESC,id DESC LIMIT 200
         ), totals AS (
           SELECT r.id,r.transcript_epoch,
             CASE WHEN count(*) FILTER (WHERE c.decision AND NOT c.verified)=0
                  THEN count(*) FILTER (WHERE c.decision) END AS decisions,
             CASE WHEN count(*) FILTER (WHERE c.delivery AND NOT c.verified)=0
                  THEN count(*) FILTER (WHERE c.delivery) END AS deliveries
           FROM runs r LEFT JOIN candidates c ON c.session_id=r.id WHERE r.live GROUP BY r.id
         )
         SELECT 0 AS section,id,transcript_epoch,decisions,deliveries,NULL AS priority,NULL AS created_at FROM totals
         UNION ALL SELECT 1,id,session_id,verified,NULL,0,created_at FROM decisions
         UNION ALL SELECT 2,id,session_id,verified,(SELECT count(*) FROM pending WHERE required),priority,created_at FROM receipts
         ORDER BY section,priority,created_at DESC,id DESC",
        actionable = ACTIONABLE_REQUEST_SQL,
    );
    let mut statement = connection.prepare(&sql)?;
    let mut rows = statement.query([serde_json::to_string(scopes)?])?;
    let mut selection = PermissionSelection::default();
    while let Some(row) = rows.next()? {
        let section: i64 = row.get(0)?;
        let id: String = row.get(1)?;
        if section == 0 {
            selection.coverage.insert(
                id,
                PermissionCoverage {
                    transcript_epoch: row.get(2)?,
                    actionable_count: row.get(3)?,
                    pending_delivery_count: row.get(4)?,
                    unverified_ids: Vec::new(),
                },
            );
            continue;
        }
        if section == 1 {
            anyhow::ensure!(
                selection.ids.len() < 2048,
                "Too many open permission requests to show safely. Refresh after some close."
            );
        } else {
            anyhow::ensure!(
                row.get::<_, i64>(4)? <= 200,
                "Too many sessions have pending answers to show safely. Refresh after delivery."
            );
        }
        if !row.get::<_, bool>(3)? {
            let run: Option<String> = row.get(2)?;
            if let Some(coverage) = run.and_then(|run| selection.coverage.get_mut(&run)) {
                coverage.unverified_ids.push(id.clone());
            }
        } else if section == 1 {
            selection.verified_decisions.insert(id.clone());
        }
        selection.ids.push(id);
    }
    Ok(selection)
}

pub fn state_rows(
    connection: &Connection,
) -> Result<(Vec<PermissionRequestDto>, Vec<PermissionRuleDto>)> {
    selected_state_rows(connection, None)
}

pub(crate) fn selected_state_rows(
    connection: &Connection,
    selection: Option<&PermissionSelection>,
) -> Result<(Vec<PermissionRequestDto>, Vec<PermissionRuleDto>)> {
    let requests = {
        let (source, order) = if selection.is_some() {
            (
                "json_each(?1) picked CROSS JOIN permission_requests pr ON pr.id=picked.value",
                "picked.key",
            )
        } else {
            (
                "permission_requests pr",
                "CASE WHEN pr.state='pending' AND native.permission_request_id IS NULL THEN 0 ELSE 1 END,
                 pr.created_at DESC LIMIT 200",
            )
        };
        let mut statement = connection.prepare(&format!(
            "SELECT pr.id,pr.project_id,pr.task_id,pr.attempt_id,pr.session_id,pr.role_generation_id,pr.role,pr.provider,pr.native_session_id,pr.tool_name,pr.input_json,pr.requested_access_json,pr.reason,pr.command_display,pr.family_json,pr.family_unavailable_reason,pr.created_at,pr.deadline_at,pr.state,pr.revision,pr.decision_kind,pr.decision_actor,pr.decision_reason,pr.decided_at,pr.matching_rule_id,pr.delivery_state,pr.delivery_reserved_at,pr.reserved_behavior,pr.delivered_at,pr.delivery_unknown_at,pr.delivery_reason,pr.consumed_at,
                    link.hook_event_id IS NOT NULL,native.resolution_kind,native.resolving_hook_event_id,native.tool_use_id,native.observed_at
             FROM {source}
             LEFT JOIN permission_request_hooks link ON link.permission_request_id=pr.id
             LEFT JOIN permission_native_resolutions native ON native.permission_request_id=pr.id
             ORDER BY {order}"
        ))?;
        let ids = selection
            .map(|s| serde_json::to_string(&s.ids))
            .transpose()?;
        let rows = statement.query_map(rusqlite::params_from_iter(ids), |row| {
            let role: String = row.get(6)?;
            let provider: String = row.get(7)?;
            let family: Option<String> = row.get(14)?;
            let state: String = row.get(18)?;
            let native_resolution = match (
                row.get::<_, Option<String>>(33)?,
                row.get::<_, Option<String>>(34)?,
                row.get::<_, Option<String>>(35)?,
                row.get::<_, Option<String>>(36)?,
            ) {
                (Some(kind), Some(hook_event_id), Some(tool_use_id), Some(observed_at)) => {
                    Some(PermissionNativeResolutionDto {
                        kind: kind.parse().map_err(|error: String| {
                            rusqlite::Error::FromSqlConversionFailure(
                                33,
                                rusqlite::types::Type::Text,
                                error.into(),
                            )
                        })?,
                        hook_event_id,
                        tool_use_id,
                        observed_at,
                    })
                }
                _ => None,
            };
            Ok(PermissionRequestDto {
                id: row.get(0)?,
                project_id: row.get(1)?,
                task_id: row.get(2)?,
                attempt_id: row.get(3)?,
                session_id: row.get(4)?,
                role_generation_id: row.get(5)?,
                role: role.parse().ok(),
                actor: role,
                provider: provider.parse().unwrap_or(Provider::Codex),
                native_session_id: row.get(8)?,
                tool_name: row.get(9)?,
                input: serde_json::from_str(&row.get::<_, String>(10)?)
                    .unwrap_or(serde_json::Value::Null),
                requested_access: row
                    .get::<_, Option<String>>(11)?
                    .and_then(|value| serde_json::from_str(&value).ok())
                    .unwrap_or(serde_json::Value::Null),
                reason: row.get(12)?,
                command_display: row.get(13)?,
                family_preview: family
                    .and_then(|value| serde_json::from_str::<FamilyCandidate>(&value).ok())
                    .map(|family| {
                        serde_json::json!({
                            "session":family.session_preview,
                            "project":family.project_preview
                        })
                    })
                    .unwrap_or(serde_json::Value::Null),
                family_unavailable_reason: row.get(15)?,
                created_at: row.get(16)?,
                deadline_at: row.get(17)?,
                actionable: state == "pending" && native_resolution.is_none(),
                state,
                revision: row.get(19)?,
                decision_kind: row.get(20)?,
                decision_actor: row.get(21)?,
                decision_reason: row.get(22)?,
                decided_at: row.get(23)?,
                matching_rule_id: row.get(24)?,
                delivery_state: row.get(25)?,
                delivery_reserved_at: row.get(26)?,
                reserved_behavior: row.get(27)?,
                delivered_at: row.get(28)?,
                delivery_unknown_at: row.get(29)?,
                delivery_reason: row.get(30)?,
                consumed_at: row.get(31)?,
                native_correlation_available: row.get(32)?,
                native_resolution,
            })
        })?;
        let collected = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        collected
    };
    let rules = {
        let mut statement = connection.prepare(
            "SELECT id,provider,project_id,role,lifetime,session_id,display_family,registered_root,repository_identity,worktree_path,executable_kind,executable_value,policy_fingerprint,created_at,revoked_at,last_used_at,use_count,revision,native_session_id
             FROM permission_rules ORDER BY created_at DESC LIMIT 200",
        )?;
        let rows = statement.query_map([], |row| {
            let provider: String = row.get(1)?;
            let role: String = row.get(3)?;
            let lifetime: String = row.get(4)?;
            Ok(PermissionRuleDto {
                id: row.get(0)?,
                provider: provider.parse().unwrap_or(Provider::Codex),
                project_id: row.get(2)?,
                role: role.parse().ok(),
                actor: role,
                lifetime: if lifetime == "project" {
                    PermissionLifetime::Project
                } else {
                    PermissionLifetime::Session
                },
                session_id: row.get(5)?,
                display_family: row.get(6)?,
                scope: serde_json::json!({
                    "registered_root":row.get::<_,String>(7)?,
                    "repository_identity":row.get::<_,String>(8)?,
                    "worktree":row.get::<_,Option<String>>(9)?,
                    "executable_kind":row.get::<_,String>(10)?,
                    "executable":row.get::<_,String>(11)?,
                    "policy_fingerprint":row.get::<_,String>(12)?,
                    "configuration_binding":"The complete validated frozen configuration fingerprint must remain compatible, including provider executable version, hook and security policy, launch arguments and environment keys, model, and effort.",
                    "native_session":row.get::<_,Option<String>>(18)?,
                    "coverage":if lifetime == "project" {
                        "current and future ready engine-owned worktrees with the same project and Git common-directory identity"
                    } else {
                        "this exact managed role/native session and worktree"
                    }
                }),
                created_at: row.get(13)?,
                revoked_at: row.get(14)?,
                last_used_at: row.get(15)?,
                use_count: row.get(16)?,
                revision: row.get(17)?,
            })
        })?;
        let collected = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        collected
    };
    Ok((requests, rules))
}

fn request_context_in(
    store: &Store,
    connection: &Connection,
    context: &PermissionActor,
    payload: &serde_json::Value,
) -> Result<(RequestContext, bool, String)> {
    let (
        native,
        status,
        capability,
        workspace,
        workspace_state,
        registered_root,
        identity,
        generation_status,
    ): (
        Option<String>,
        String,
        Option<String>,
        String,
        String,
        String,
        String,
        String,
    ) = {
        connection.query_row(
            "SELECT s.native_session_id,s.status,s.capability_key,COALESCE((SELECT materialization_path FROM single_agent_review_deliveries WHERE session_id=s.id AND role_generation_id=rg.id AND transcript_epoch=s.transcript_epoch AND state='launched'),w.path),w.state,p.repository_path,p.repository_identity,rg.status
             FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
             JOIN attempts a ON a.id=rg.attempt_id JOIN tasks t ON t.id=a.task_id
             JOIN projects p ON p.id=t.project_id JOIN workspaces w ON w.attempt_id=a.id
             WHERE s.id=?1 AND rg.id=?2 AND a.id=?3 AND t.id=?4 AND p.id=?5 AND s.transcript_epoch=?6",
            params![
                context.session_id,
                context.role_generation_id,
                context.attempt_id,
                context.task_id,
                context.project_id,
                context.transcript_epoch
            ],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            },
        )?
    };
    let profile = crate::providers::require_session_profile(
        connection,
        &store.compatibility_bundles,
        &context.session_id,
        &context.transcript_epoch,
        context.provider,
    )?;
    let structured_writer = context.provider == Provider::Codex
        && crate::providers::codex::is_structured_version(&profile);
    let expected = match context.actor.as_str() {
        crate::domain::ExecutionActor::SINGLE_AGENT_KEY => CODEX_WRITER_TRANSPORT,
        "implementer" => TRIP_TRANSPORT,
        _ if structured_writer => bail!("Read-only Codex roles cannot request command approval"),
        _ => "",
    };
    if (structured_writer && payload["transport"] != expected)
        || (!structured_writer && structured_codex_transport(payload))
    {
        bail!("Codex command transport does not match the running writer")
    }
    if structured_writer
        && (payload["tool_name"] != "exec_command"
            || !payload["tool_input"]["command"].is_string()
            || !payload["cwd"].is_string()
            || !payload["tool_input"]["cwd"].is_string()
            || ["turn_id", "tool_use_id", "hook_invocation_nonce"]
                .iter()
                .any(|key| {
                    payload[key]
                        .as_str()
                        .is_none_or(|id| id.trim().is_empty() || id.len() > 256)
                }))
    {
        bail!("Codex did not supply an exact command, folder and invocation identity")
    }
    if status != "running"
        || generation_status == "replaced"
        || generation_status == "revoked"
        || workspace_state != "ready"
    {
        bail!("permission request is not attached to a current running generation and ready workspace")
    }
    let native = native.filter(|value| !value.is_empty()).ok_or_else(|| {
        anyhow!("managed SessionStart has not latched a native session candidate")
    })?;
    if payload
        .get("session_id")
        .and_then(serde_json::Value::as_str)
        != Some(native.as_str())
    {
        bail!("permission request native session contradicts the managed SessionStart candidate")
    }
    let capability = capability
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("session has no frozen permission policy fingerprint"))?;
    let workspace =
        std::fs::canonicalize(workspace).context("canonicalize recorded managed worktree")?;
    let registered_root =
        std::fs::canonicalize(registered_root).context("canonicalize registered project root")?;
    validate_call_cwd(payload, &workspace)?;
    let repository = crate::workspace::inspect(&workspace)?;
    if repository.identity != identity {
        bail!("managed worktree no longer has the registered Git common-directory identity")
    }
    let task_command = eligible_task_command(context, &profile, payload);
    Ok((
        RequestContext {
            native_session_id: native,
            workspace,
            registered_root,
            repository_identity: identity,
            policy_fingerprint: capability,
        },
        task_command,
        profile,
    ))
}

fn classify_family(
    provider: Provider,
    actor: &str,
    tool_name: &str,
    input: &serde_json::Value,
    context: &RequestContext,
) -> Result<(FamilyCandidate, Option<String>)> {
    validate_exact_action(provider, tool_name, input)?;
    let (argv, display) = command_argv(provider, tool_name, input)?;
    validate_call_cwd(input, &context.workspace)?;
    let executable = argv
        .first()
        .ok_or_else(|| anyhow!("empty commands cannot become reusable rules"))?;
    require_family_executable(executable)?;
    let (kind, value, canonical) = resolve_executable(executable, &context.workspace)?;
    require_family_executable(&canonical)?;
    let display_family = if kind == "project_relative" {
        format!("./{value} with all arguments")
    } else {
        format!("{canonical} with all arguments")
    };
    let warning = if provider == Provider::Codex {
        "The requested rule trusts this executable family even if its content later changes, with all current and future arguments. The enforced Codex profile remains active; Codex Implementer still requires exact current native validation. Native approvals may be reused without an inbox request, and app Revoke affects app-owned rules only. This request does not grant blanket agent access, confine command effects to cwd, or itself establish provider capability or production support."
    } else {
        "The requested rule trusts this executable family even if its content later changes, with all current and future arguments. It does not grant blanket agent access, confine command effects to cwd, or establish provider capability or production support."
    };
    let session_preview = serde_json::json!({
        "lifetime":"session",
        "command_family":display_family,
        "arguments":"all",
        "provider":provider,
        "role":actor,
        "native_session":context.native_session_id,
        "worktree":context.workspace,
        "coverage":"this exact managed role/native session and worktree",
        "configuration_binding":"The complete validated frozen configuration fingerprint must remain compatible, including model and effort.",
        "warning":warning
    });
    let project_preview = serde_json::json!({
        "lifetime":"project",
        "command_family":display_family,
        "arguments":"all",
        "provider":provider,
        "role":actor,
        "registered_root":context.registered_root,
        "coverage":"current and future ready engine-owned worktrees with the same project and Git common-directory identity",
        "configuration_binding":"The complete validated frozen configuration fingerprint must remain compatible, including model and effort.",
        "warning":warning
    });
    Ok((
        FamilyCandidate {
            executable_kind: kind,
            executable_value: value,
            display_family,
            canonical_executable: canonical,
            registered_root: context.registered_root.to_string_lossy().into_owned(),
            repository_identity: context.repository_identity.clone(),
            worktree_path: context.workspace.to_string_lossy().into_owned(),
            session_preview,
            project_preview,
        },
        display,
    ))
}

pub(crate) fn service_check_family(
    connection: &Connection,
    attempt_id: &str,
    command_kind: &str,
    executable: Option<&str>,
    cwd: &str,
) -> Result<ServiceCheckFamily> {
    if command_kind != "structured_argv" {
        bail!("exact shell commands remain exact-only and cannot become reusable families")
    }
    let executable = executable.ok_or_else(|| anyhow!("structured check executable is missing"))?;
    require_family_executable(executable)?;
    let (project_id, root, identity, worktree): (String, String, String, String) = connection
        .query_row(
            "SELECT p.id,p.repository_path,p.repository_identity,w.path
             FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
             JOIN workspaces w ON w.attempt_id=a.id
             WHERE a.id=?1 AND p.internal_purpose IS NULL AND w.state='ready'
               AND w.repository_identity=p.repository_identity",
            params![attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?
        .ok_or_else(|| anyhow!("selected check has no current service-owned project worktree"))?;
    let worktree =
        std::fs::canonicalize(&worktree).context("canonicalize selected-check worktree")?;
    let registered_root =
        std::fs::canonicalize(&root).context("canonicalize registered project root")?;
    let inspected = crate::workspace::inspect(&worktree)?;
    if inspected.identity != identity {
        bail!("selected-check worktree no longer has the registered repository identity")
    }
    let execution_cwd = crate::trip::contained_path(&worktree, cwd, true)?;
    if !execution_cwd.is_dir() {
        bail!("selected check working directory must be a contained directory")
    }
    let (kind, value, canonical) =
        resolve_executable_in_root(executable, &execution_cwd, &worktree)?;
    require_family_executable(&canonical)?;
    let display_family = if kind == "project_relative" {
        format!("./{value} with all arguments")
    } else {
        format!("{canonical} with all arguments")
    };
    let preview = serde_json::json!({
        "source":"service_check",
        "lifetime":"project",
        "project_id":project_id,
        "command_family":display_family,
        "arguments":"all current and future arguments after independent check selection/review",
        "registered_root":registered_root,
        "repository_identity":identity,
        "worktree":worktree,
        "coverage":"service-owned selected checks for this project and Git worktree identity only",
        "warning":"This rule replaces only the repetitive service-check permission decision. Current check selection, candidate, inputs, working directory, freshness, and build-owner gates still apply. It is distinct from native agent sandbox permissions and grants no shell or agent access."
    });
    Ok(ServiceCheckFamily {
        executable_kind: kind,
        executable_value: value,
        display_family,
        registered_root: registered_root.to_string_lossy().into_owned(),
        repository_identity: identity,
        worktree_path: worktree.to_string_lossy().into_owned(),
        preview,
    })
}

pub(crate) fn matching_service_check_rule(
    connection: &Connection,
    attempt_id: &str,
    family: &ServiceCheckFamily,
) -> Result<Option<(String, i64)>> {
    // Ambiguous lineage cannot grant access, but exact decisions and the
    // permission history must remain available while the rules are reviewed.
    match service_check_rule_for_approval(connection, attempt_id, family) {
        Err(error) if error.is::<ConflictingCheckRules>() => Ok(None),
        result => result,
    }
}

#[derive(Debug, thiserror::Error)]
#[error(
    "Conflicting service-check rules. Review the project permissions before approving this family."
)]
struct ConflictingCheckRules;

pub(crate) fn service_check_rule_for_approval(
    connection: &Connection,
    attempt_id: &str,
    family: &ServiceCheckFamily,
) -> Result<Option<(String, i64)>> {
    let mut statement = connection.prepare(
        "SELECT r.id,r.revision,r.revoked_at,w.path,p.repository_path
         FROM trip_check_permission_rules r
         JOIN attempts a ON a.id=?1 JOIN tasks t ON t.id=a.task_id
         JOIN projects p ON p.id=t.project_id JOIN workspaces w ON w.attempt_id=a.id
         WHERE r.project_id=p.id AND r.source='service_check'
           AND r.registered_root=?2 AND r.repository_identity=?3
           AND r.executable_kind=?4 AND r.executable_value=?5
           AND p.repository_identity=r.repository_identity AND p.internal_purpose IS NULL
           AND w.state='ready' AND w.repository_identity=r.repository_identity
           AND EXISTS(SELECT 1 FROM trip_check_authorizations issued
               JOIN attempts origin ON origin.id=issued.attempt_id
               JOIN tasks owner ON owner.id=origin.task_id
               WHERE issued.matching_rule_id=r.id AND issued.decision='approved'
                 AND issued.lifetime='family' AND owner.project_id=r.project_id)
         ORDER BY r.rowid DESC",
    )?;
    let mut rows = statement.query(params![
        attempt_id,
        family.registered_root,
        family.repository_identity,
        family.executable_kind,
        family.executable_value,
    ])?;
    // Issuance and its family authorization commit together. Imported copies
    // without that link cannot defeat a revocation or a subsequent regrant.
    let Some(latest) = rows.next()? else {
        return Ok(None);
    };
    let id: String = latest.get(0)?;
    let revision: i64 = latest.get(1)?;
    let revoked: Option<String> = latest.get(2)?;
    let workspace: String = latest.get(3)?;
    let root: String = latest.get(4)?;
    while let Some(older) = rows.next()? {
        if older.get::<_, Option<String>>(2)?.is_none() {
            return Err(ConflictingCheckRules.into());
        }
    }
    if revoked.is_some() {
        return Ok(None);
    }
    if revision != 1
        || canonical_text(Path::new(&workspace))? != family.worktree_path
        || canonical_text(Path::new(&root))? != family.registered_root
    {
        return Err(ConflictingCheckRules.into());
    }
    Ok(Some((id, revision)))
}

fn executable_basename(executable: &str) -> &str {
    Path::new(executable)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or(executable)
}

fn invalid_shell_character(character: char) -> bool {
    (character.is_ascii_control() && character != '\t')
        || (!character.is_ascii() && character.is_whitespace())
}

fn require_family_executable(executable: &str) -> Result<()> {
    if executable.contains('=')
        || executable.starts_with('~')
        || executable.chars().any(invalid_shell_character)
    {
        bail!("unsafe executable spelling remains exact-only")
    }
    if is_interpreter_or_wrapper(&executable_basename(executable).to_ascii_lowercase()) {
        bail!("shell, interpreter, environment, or privilege wrappers remain exact-only")
    }
    let path = Path::new(executable);
    if path.is_absolute() && is_configured_shell(path) {
        bail!("the configured shell remains exact-only")
    }
    Ok(())
}

fn is_configured_shell(canonical: &Path) -> bool {
    std::env::var_os("SHELL")
        .and_then(|shell| std::fs::canonicalize(shell).ok())
        .as_deref()
        == Some(canonical)
}

fn is_shell(basename: &str) -> bool {
    matches!(
        basename,
        "sh" | "bash"
            | "zsh"
            | "dash"
            | "ash"
            | "ksh"
            | "csh"
            | "tcsh"
            | "fish"
            | "mksh"
            | "yash"
            | "nu"
            | "pwsh"
            | "powershell"
    )
}

fn is_interpreter_or_wrapper(basename: &str) -> bool {
    let unversioned = basename.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    is_shell(unversioned)
        || matches!(
            unversioned,
            "env"
                | "nohup"
                | "nice"
                | "timeout"
                | "stdbuf"
                | "setsid"
                | "xargs"
                | "sudo"
                | "doas"
                | "su"
                | "exec"
                | "eval"
                | "command"
                | "builtin"
                | "python"
                | "pythonw"
                | "pypy"
                | "node"
                | "nodejs"
                | "deno"
                | "bun"
                | "ruby"
                | "perl"
                | "php"
                | "lua"
                | "luajit"
                | "awk"
                | "gawk"
                | "mawk"
                | "nawk"
                | "sed"
                | "osascript"
                | "swift"
                | "expect"
                | "tclsh"
                | "wish"
                | "guile"
                | "rscript"
                | "r"
                | "julia"
                | "java"
                | "groovy"
                | "scala"
                | "kotlin"
                | "open"
                | "launchctl"
                | "arch"
                | "caffeinate"
                | "script"
                | "find"
                | "ssh"
                | "scp"
                | "rsync"
                | "tar"
                | "zip"
                | "unzip"
        )
        || [
            "python", "pythonw", "pypy", "ruby", "perl", "php", "lua", "node", "nodejs",
        ]
        .into_iter()
        .any(|prefix| {
            basename
                .strip_prefix(prefix)
                .is_some_and(|suffix| suffix.as_bytes().first().is_some_and(u8::is_ascii_digit))
        })
}

fn is_shell_invocation(executable: &str) -> bool {
    if is_shell(&executable_basename(executable).to_ascii_lowercase()) {
        return true;
    }
    if !Path::new(executable).is_absolute() {
        return false;
    }
    std::fs::canonicalize(executable).is_ok_and(|canonical| {
        canonical
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| is_shell(&name.to_ascii_lowercase()))
            || is_configured_shell(&canonical)
    })
}

fn command_argv(
    provider: Provider,
    tool_name: &str,
    input: &serde_json::Value,
) -> Result<(Vec<String>, Option<String>)> {
    if provider == Provider::Claude && tool_name != "Bash" {
        bail!("only Claude Bash PermissionRequest inputs have a reusable command adapter")
    }
    if provider == Provider::Codex
        && !matches!(
            tool_name.to_ascii_lowercase().as_str(),
            "shell" | "shell_command" | "exec_command" | "command" | "bash"
        )
    {
        bail!("this Codex tool has no reusable local command adapter")
    }
    let command = consistent_command_field(input)?
        .ok_or_else(|| anyhow!("provider input has no recognized command field"))?;
    match command {
        serde_json::Value::String(script) => Ok((simple_argv(script)?, Some(script.clone()))),
        serde_json::Value::Array(values) if provider == Provider::Codex => {
            let argv = values
                .iter()
                .map(|value| {
                    value
                        .as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| anyhow!("command argv contains a non-string value"))
                })
                .collect::<Result<Vec<_>>>()?;
            if let Some(shell) = argv
                .first()
                .filter(|executable| is_shell_invocation(executable))
            {
                let [_, flag, script] = argv.as_slice() else {
                    bail!("shell argv remains exact-only outside a three-argument invocation")
                };
                if !matches!(flag.as_str(), "-c" | "-lc") || !allowed_shell(shell) {
                    bail!("shell argv requires a trusted absolute shell and -c or -lc")
                }
                let parsed = simple_argv(script)?;
                if parsed
                    .first()
                    .is_some_and(|value| is_shell_invocation(value))
                {
                    bail!("nested interpreter chains cannot become reusable rules")
                }
                Ok((parsed, Some(script.clone())))
            } else if argv
                .iter()
                .any(|value| value.chars().any(invalid_shell_character))
            {
                bail!("control characters or Unicode whitespace cannot become a reusable rule")
            } else {
                Ok((argv, None))
            }
        }
        _ => bail!("provider command shape is not supported for reusable matching"),
    }
}

fn validate_stored_action(
    provider: Provider,
    tool_name: &str,
    input_json: &str,
    digest: &str,
) -> Result<()> {
    if input_json.len() > MAX_INPUT_BYTES
        || hex::encode(Sha256::digest(input_json.as_bytes())) != digest
    {
        bail!("The exact permission request changed before approval.")
    }
    let input = serde_json::from_str(input_json)
        .context("permission request no longer contains its exact structured action")?;
    validate_exact_action(provider, tool_name, &input)
}

pub(crate) fn validate_exact_action(
    provider: Provider,
    tool_name: &str,
    input: &serde_json::Value,
) -> Result<()> {
    if provider == Provider::Agy {
        bail!("This provider has no task shell permission adapter.")
    }
    if provider == Provider::Claude && tool_name != "Bash" {
        bail!("only a complete Claude Bash action can be represented by this permission bridge")
    }
    if input
        .get("dangerouslyDisableSandbox")
        .is_some_and(|v| v != false)
    {
        bail!(LOCAL_TASK_ONLY)
    }
    if provider == Provider::Codex
        && !matches!(
            tool_name.to_ascii_lowercase().as_str(),
            "shell" | "shell_command" | "exec_command" | "command" | "bash"
        )
    {
        bail!("this Codex tool has no exact-action adapter for one-time approval")
    }
    let command = consistent_command_field(input)?
        .ok_or_else(|| anyhow!("provider input has no recognized command, cmd, or argv action"))?;
    match command {
        serde_json::Value::String(script) if !script.trim().is_empty() => {
            if !local_task_script(script) {
                bail!(LOCAL_TASK_ONLY)
            }
            Ok(())
        }
        serde_json::Value::String(_) => {
            bail!("provider command is empty and cannot be approved")
        }
        serde_json::Value::Array(values) if provider == Provider::Codex => {
            if values.is_empty() {
                bail!("provider command argv is empty and cannot be approved")
            }
            let argv = values
                .iter()
                .map(|value| {
                    value
                        .as_str()
                        .ok_or_else(|| anyhow!("provider command argv contains a non-string value"))
                })
                .collect::<Result<Vec<_>>>()?;
            if argv
                .first()
                .is_none_or(|executable| executable.trim().is_empty())
            {
                bail!("provider command argv has no nonempty executable")
            }
            if argv.len() == 3
                && matches!(argv[1], "-c" | "-lc")
                && Path::new(argv[0])
                    .file_name()
                    .and_then(|part| part.to_str())
                    .is_some_and(|part| ["sh", "bash", "zsh"].contains(&part))
                && argv[2].trim().is_empty()
            {
                bail!("provider shell argv has an empty script")
            }
            if !local_task_argv(&argv, 0) {
                bail!(LOCAL_TASK_ONLY)
            }
            Ok(())
        }
        serde_json::Value::Array(_) => {
            bail!("Claude Bash requires one complete command string")
        }
        _ => bail!("provider command has the wrong type for exact one-time approval"),
    }
}

fn consistent_command_field(input: &serde_json::Value) -> Result<Option<&serde_json::Value>> {
    let fields = ["command", "cmd", "argv"]
        .into_iter()
        .filter_map(|name| input.get(name))
        .collect::<Vec<_>>();
    let Some(first) = fields.first().copied() else {
        return Ok(None);
    };
    if fields.iter().skip(1).any(|value| *value != first) {
        bail!("provider input contains contradictory command, cmd, or argv fields")
    }
    Ok(Some(first))
}

pub(crate) fn command_text(
    provider: Provider,
    tool_name: &str,
    input: &serde_json::Value,
) -> Option<String> {
    validate_exact_action(provider, tool_name, input).ok()?;
    let command = consistent_command_field(input).ok().flatten()?;
    match command {
        serde_json::Value::String(value) => Some(value.clone()),
        serde_json::Value::Array(_) if provider == Provider::Codex => None,
        _ => None,
    }
}

fn role_protocol_action(
    connection: &Connection,
    session_id: &str,
    provider: Provider,
    actor: &str,
    tool_name: &str,
    input: &serde_json::Value,
) -> Result<bool> {
    if provider != Provider::Claude || tool_name != "Bash" {
        return Ok(false);
    }
    let launch: Option<String> = connection
        .query_row(
            "SELECT launch_config_json FROM sessions WHERE id=?1",
            params![session_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    let Some(launch) =
        launch.and_then(|value| serde_json::from_str::<crate::domain::LaunchConfig>(&value).ok())
    else {
        return Ok(false);
    };
    if launch.provider != provider
        || launch.role == RoleKind::Implementer
        || launch.role.to_string() != actor
    {
        return Ok(false);
    }
    let Ok(workspace) = launch.cwd.canonicalize() else {
        return Ok(false);
    };
    if validate_call_cwd(input, &workspace).is_err() {
        return Ok(false);
    }
    if crate::providers::claude::is_main_listing(&launch, input) {
        // Only the exact listing accepted by this session's PreToolUse guard
        // is eligible for a one-time decision. No reusable shell authority.
        return Ok(connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions s JOIN hook_events h ON h.session_id=s.id
             LEFT JOIN resume_invocations ri ON ri.session_id=s.id AND ri.transcript_epoch=s.transcript_epoch
             WHERE s.id=?1 AND s.status='running' AND h.role_generation_id=s.role_generation_id
               AND h.rowid>CASE WHEN ri.id IS NULL THEN s.initial_hook_event_boundary_rowid ELSE ri.hook_event_boundary_rowid END
               AND h.native_session_id=s.native_session_id AND h.event_name='PreToolUse'
               AND json_extract(h.payload_json,'$.tool_name')='Bash'
               AND json_extract(h.payload_json,'$.tool_input.command')=?2
               AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=(
                 SELECT attempt_id FROM role_generations WHERE id=s.role_generation_id)
                 AND c.kind='main_checkout_verify' AND c.state IN ('native_requested','native_running','native_stopping')))",
            params![session_id, input["command"].as_str()],
            |row| row.get(0),
        )?);
    }
    let Some(allowed) = launch.security_policy["allowed_operations"].as_array() else {
        return Ok(false);
    };
    let executables = allowed
        .iter()
        .filter_map(|rule| rule.as_str())
        .filter_map(|rule| rule.strip_prefix("Bash(")?.strip_suffix(" role report:*)"))
        .collect::<Vec<_>>();
    let [executable] = executables.as_slice() else {
        return Ok(false);
    };
    if !Path::new(executable).is_absolute()
        || !launch
            .argv
            .iter()
            .any(|argument| argument == &format!("Bash({executable} role report:*)"))
    {
        return Ok(false);
    }
    if is_direct_role_command(provider, tool_name, input, Path::new(executable), "report") {
        return Ok(true);
    }
    let granted_once = |suffix: &str| {
        let grant = format!("Bash({executable} {suffix}");
        allowed
            .iter()
            .filter(|rule| rule.as_str() == Some(grant.as_str()))
            .count()
            == 1
            && launch
                .argv
                .iter()
                .filter(|argument| **argument == grant)
                .count()
                == 1
    };
    // Qualification uses direct context. A retained runtime recall must
    // report from memory, including when a pending approval crosses resume.
    let fixture: Option<bool> = connection.query_row(
        "SELECT CASE WHEN validation_cell IN ('trip_setup_probe','trip_setup_discovery') THEN 1
                     WHEN validation_cell='trip_runtime_probe' THEN resume_count=0 END
         FROM sessions WHERE id=?1",
        [session_id],
        |row| row.get(0),
    )?;
    if let Some(can_read) = fixture {
        return Ok(can_read
            && granted_once("role context)")
            && is_direct_role_command(
                provider,
                tool_name,
                input,
                Path::new(executable),
                "context",
            ));
    }
    for (operation, suffix) in [
        ("context_index", "role context --index)"),
        ("context_page", "role context --page:*)"),
    ] {
        if granted_once(suffix)
            && is_direct_role_command(provider, tool_name, input, Path::new(executable), operation)
        {
            return Ok(true);
        }
    }
    if launch.role != RoleKind::Manager
        || !crate::providers::claude::uses_isolated_trip_policy(launch.profile_version())
        || (launch.security_policy.get("checkout_scope").is_some()
            && (launch.security_policy["claude_main_guard"] != "claude-main-guard-v1"
                || !crate::providers::supports_direct_checkout(
                    provider,
                    &launch.executable_version,
                    launch.profile_version(),
                    false,
                )))
        || !input["command"].is_string()
        || ["dangerouslyDisableSandbox", "run_in_background"]
            .iter()
            .any(|&key| input.get(key).is_some_and(|v| v.as_bool() != Some(false)))
    {
        return Ok(false);
    }
    let Ok((argv, _)) = command_argv(provider, tool_name, input) else {
        return Ok(false);
    };
    let [helper, role, operation, flag, body] = argv.as_slice() else {
        return Ok(false);
    };
    if helper.as_str() != *executable
        || role != "role"
        || !matches!(operation.as_str(), "select-checks" | "submit-conformance")
        || flag != "--json"
        || !body.trim_start().starts_with('{')
        || !granted_once(&format!("role {operation}:*)"))
        || canonical_text(Path::new(executable)).ok().as_deref() != Some(*executable)
        || std::env::current_exe().ok().as_deref() != Some(Path::new(executable))
    {
        return Ok(false);
    }
    manager_protocol_action(
        connection,
        session_id,
        &launch.executable_version,
        operation,
        body,
    )
}

fn manager_protocol_action(
    connection: &Connection,
    session_id: &str,
    version: &str,
    operation: &str,
    body: &str,
) -> Result<bool> {
    match operation {
        "select-checks" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Selection {
                check_ids: Vec<uuid::Uuid>,
            }
            if !serde_json::from_str::<Selection>(body)
                .is_ok_and(|selection| !selection.check_ids.is_empty())
            {
                return Ok(false);
            }
            Ok(connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
                 JOIN attempts a ON a.id=g.attempt_id WHERE s.id=?1 AND s.executable_version=?2
                   AND s.validation_cell IS NULL AND g.role='manager' AND a.phase='planning')",
                params![session_id, version],
                |row| row.get(0),
            )?)
        }
        "submit-conformance" => {
            // Bind the envelope to this candidate. The role endpoint validates the evidence.
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Conformance<'a> {
                candidate_hash: &'a str,
                config_hash: &'a str,
                acceptance: serde_json::Value,
                ownership: serde_json::Value,
                documentation: serde_json::Value,
                test_policy: serde_json::Value,
                readability: serde_json::Value,
            }
            let Ok(data) = serde_json::from_str::<Conformance<'_>>(body) else {
                return Ok(false);
            };
            if data.candidate_hash.is_empty()
                || data.config_hash.is_empty()
                || !data.acceptance.is_array()
                || !data.ownership.is_object()
                || !data.documentation.is_object()
                || !data.test_policy.is_object()
                || !data.readability.is_object()
            {
                return Ok(false);
            }
            Ok(connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
                 JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
                 JOIN role_settings rs ON rs.task_id=t.id AND rs.role='manager' AND rs.effective_generation_id=g.id
                 JOIN trip_project_state p ON p.project_id=t.project_id
                 JOIN trip_config_revisions r ON r.id=p.active_config_revision_id AND r.project_id=t.project_id
                 WHERE s.id=?1 AND s.executable_version=?2 AND s.validation_cell IS NULL
                   AND g.role='manager' AND a.phase='checks' AND a.candidate_hash=?3 AND r.configuration_hash=?4
                   AND (NOT EXISTS(SELECT 1 FROM task_branch_owners WHERE attempt_id=a.id)
                     OR EXISTS(SELECT 1 FROM sealed_local_candidates WHERE attempt_id=a.id AND candidate_hash=?3)))",
                params![session_id, version, data.candidate_hash, data.config_hash],
                |row| row.get(0),
            )?)
        }
        _ => Ok(false),
    }
}

pub(crate) fn is_direct_role_command(
    provider: Provider,
    tool_name: &str,
    input: &serde_json::Value,
    role_executable: &Path,
    operation: &str,
) -> bool {
    let Ok((argv, _)) = command_argv(provider, tool_name, input) else {
        return false;
    };
    if argv
        .first()
        .is_none_or(|executable| Path::new(executable) != role_executable)
    {
        return false;
    }
    match operation {
        "context" => argv.len() == 3 && argv[1..] == ["role", "context"],
        "context_index" => argv.len() == 4 && argv[1..] == ["role", "context", "--index"],
        "context_page" => {
            argv.len() == 5
                && argv[1..4] == ["role", "context", "--page"]
                && crate::task_cli::RoleContextCursor::parse(&argv[4]).is_ok()
        }
        "report" => {
            (argv.len() == 5
                && argv[1..4] == ["role", "report", "--json"]
                && !argv[4].trim().is_empty())
                || (argv.len() >= 4
                    && argv[1..3] == ["role", "report"]
                    && (crate::domain::parse_runtime_role_report_args(&argv[3..]).is_ok()
                        || crate::domain::parse_functional_role_report_args(&argv[3..]).is_ok()))
        }
        _ => false,
    }
}

pub(crate) fn direct_functional_report(
    provider: Provider,
    tool_name: &str,
    input: &serde_json::Value,
    role_executable: &Path,
) -> Option<crate::domain::RoleResultReport> {
    let (argv, _) = command_argv(provider, tool_name, input).ok()?;
    if argv.len() < 4 || Path::new(&argv[0]) != role_executable || argv[1..3] != ["role", "report"]
    {
        return None;
    }
    crate::domain::parse_functional_role_report_args(&argv[3..]).ok()
}

pub(crate) fn is_filtered_role_context_command(script: &str, role_executable: &Path) -> bool {
    let mut quote = None;
    let mut escaped = false;
    let mut pipe = None;
    for (index, character) in script.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match (quote, character) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), _) => {}
            (_, '\\') => escaped = true,
            (None, '\'' | '"') => quote = Some(character),
            (None, '|') => {
                if pipe.replace(index).is_some() {
                    return false;
                }
            }
            _ => {}
        }
    }
    let Some(pipe) = pipe else {
        return false;
    };
    let (Ok(context), Ok(filter)) = (
        simple_argv(&script[..pipe]),
        simple_argv(&script[pipe + 1..]),
    ) else {
        return false;
    };
    context.len() == 3
        && Path::new(&context[0]) == role_executable
        && context[1..] == ["role", "context"]
        && filter.len() == 3
        && matches!(filter[0].as_str(), "grep" | "/usr/bin/grep")
        && matches!(filter[1].as_str(), "-o" | "--only-matching")
        && !filter[2].is_empty()
        && !filter[2].starts_with('-')
}

fn validate_call_cwd(input: &serde_json::Value, expected: &Path) -> Result<()> {
    let fields = [input.get("cwd"), input.get("workdir")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    for value in fields {
        let cwd = value
            .as_str()
            .ok_or_else(|| anyhow!("per-call cwd/workdir must be a string"))?;
        if std::fs::canonicalize(cwd).ok().as_deref() != Some(expected) {
            bail!("per-call cwd/workdir contradicts the recorded managed worktree")
        }
    }
    Ok(())
}

const LOCAL_TASK_ONLY: &str = "Task commands must stay local. Publishing, changing Git refs or administration, and unverified Git commands cannot be approved here.";

pub(crate) fn local_task_script(script: &str) -> bool {
    inspect_script(script, 0)
}

pub(crate) fn validate_check_command(
    executable: Option<&str>,
    arguments: &[String],
    shell: Option<&str>,
) -> Result<()> {
    let local = match (executable, shell) {
        (Some(program), None) => {
            if arguments.len() > 64 || arguments.iter().any(|arg| arg.len() > 4096) {
                bail!("configured check arguments exceed bounded limits")
            }
            let argv: Vec<_> = std::iter::once(program)
                .chain(arguments.iter().map(String::as_str))
                .collect();
            local_task_argv(&argv, 0)
        }
        (None, Some(script)) if arguments.is_empty() => local_task_script(script),
        _ => false,
    };
    if !local {
        bail!(LOCAL_TASK_ONLY)
    }
    Ok(())
}

// Only direct invocations are identifiable here. Child processes still need
// the provider's filesystem and transport restrictions.
fn inspect_script(script: &str, depth: usize) -> bool {
    if depth > 4 || script.len() > MAX_INPUT_BYTES || script.contains('\0') {
        return false;
    }
    let Ok(words) = shell_words(script, true) else {
        return false;
    };
    words.split(|s| s == BREAK).all(|segment| {
        let mut argv = Vec::new();
        let mut words = segment.iter().peekable();
        while let Some(word) = words.next() {
            if word == REDIRECT {
                if words.next().is_some_and(|path| git_metadata(path)) {
                    return false;
                }
            } else if !(word.bytes().all(|b| b.is_ascii_digit())
                && words.peek().is_some_and(|next| next.as_str() == REDIRECT))
            {
                argv.push(word.as_str());
            }
        }
        local_task_argv(&argv, depth)
    })
}

fn git_metadata(path: &str) -> bool {
    path.split(['/', '='])
        .any(|part| part.eq_ignore_ascii_case(".git"))
}

fn skip_options<'a, 'b>(mut args: &'a [&'b str], values: &[&str]) -> &'a [&'b str] {
    while let Some((&option, rest)) = args.split_first() {
        if !option.starts_with('-') {
            break;
        }
        if option == "--" {
            return rest;
        }
        args = if values.contains(&option) {
            rest.get(1..).unwrap_or_default()
        } else {
            rest
        };
    }
    args
}

fn local_git(args: &[&str]) -> bool {
    if args.iter().enumerate().any(|(i, arg)| {
        (arg.starts_with("--output=") || (i > 0 && args[i - 1] == "--output")) && git_metadata(arg)
    }) {
        return false;
    }
    let args = skip_options(
        args,
        &[
            "-C",
            "-c",
            "--git-dir",
            "--work-tree",
            "--namespace",
            "--config-env",
            "--super-prefix",
        ],
    );
    match args {
        []
        | ["status" | "diff" | "diff-index" | "diff-files" | "diff-tree" | "log" | "show"
        | "blame" | "grep" | "describe" | "ls-files" | "ls-tree" | "cat-file" | "rev-parse"
        | "rev-list" | "for-each-ref" | "show-ref" | "merge-base" | "name-rev" | "shortlog"
        | "check-ignore" | "check-attr" | "check-ref-format" | "hash-object" | "version"
        | "help" | "add" | "restore" | "apply" | "diffstat" | "range-diff", ..] => true,
        ["branch", options @ ..] => options.iter().all(|arg| {
            matches!(
                *arg,
                "-a" | "--all"
                    | "-r"
                    | "--remotes"
                    | "-l"
                    | "--list"
                    | "--show-current"
                    | "-v"
                    | "-vv"
            )
        }),
        ["symbolic-ref", options @ .., "HEAD"] => options
            .iter()
            .all(|arg| matches!(*arg, "--short" | "--quiet" | "-q")),
        ["remote"]
        | ["remote", "-v" | "--verbose"]
        | ["remote", "get-url", ..]
        | ["worktree", "list", ..]
        | ["tag"]
        | ["tag", "-l" | "--list", ..]
        | ["config", "--get" | "--get-all" | "--list" | "-l" | "--get-regexp", ..]
        | ["submodule", "status", ..] => true,
        _ => false,
    }
}

fn api_write(args: &[&str], gh: bool) -> bool {
    args.iter().enumerate().any(|(i, &arg)| {
        let method = match arg {
            "-X" | "--method" | "--request" => args.get(i + 1).copied(),
            _ => arg
                .strip_prefix("-X")
                .or_else(|| arg.strip_prefix("--method="))
                .or_else(|| arg.strip_prefix("--request=")),
        };
        let short_flags = arg.starts_with('-') && !arg.starts_with("--");
        method.is_some_and(|m| !matches!(m.to_ascii_uppercase().as_str(), "GET" | "HEAD"))
            || (short_flags && method.is_none() && arg.contains(['X', 'd', 'F', 'T']))
            || (gh && arg.starts_with("-f"))
            || [
                "--data",
                "--form",
                "--upload-file",
                "--field",
                "--raw-field",
                "--input",
                "--post-",
                "--body-",
                "--json",
            ]
            .iter()
            .any(|&flag| arg.starts_with(flag))
            || matches!(
                arg.to_ascii_uppercase().as_str(),
                "POST" | "PUT" | "PATCH" | "DELETE"
            )
    })
}

fn controls_git(value: &str) -> bool {
    let key = value.split('=').next().unwrap_or_default();
    matches!(
        key,
        "SSH_AUTH_SOCK"
            | "GIT_ALLOW_PROTOCOL"
            | "GIT_PROTOCOL_FROM_USER"
            | "GIT_PROTOCOL"
            | "GIT_DIR"
            | "GIT_COMMON_DIR"
            | "GIT_WORK_TREE"
            | "GIT_INDEX_FILE"
            | "GIT_ASKPASS"
            | "GIT_EXEC_PATH"
            | "GIT_TERMINAL_PROMPT"
            | "GIT_NO_LAZY_FETCH"
    ) || key.starts_with("GIT_SSH")
        || key.starts_with("GIT_CONFIG")
}

fn local_task_argv(mut argv: &[&str], depth: usize) -> bool {
    while let Some((&program, args)) = argv.split_first() {
        if program.contains('=') {
            if controls_git(program) {
                return false;
            }
            argv = args;
            continue;
        }
        let name = executable_basename(program).to_ascii_lowercase();
        match name.as_str() {
            "if" | "then" | "else" | "elif" | "while" | "until" | "do" | "!" | "{" => argv = args,
            "command" | "time" | "nohup" => argv = skip_options(args, &[]),
            "exec" => argv = skip_options(args, &["-a"]),
            "sudo" => argv = skip_options(args, &["-u", "-g", "--user", "--group"]),
            "nice" | "xargs" => argv = skip_options(args, &["-n", "-P", "-I", "-L"]),
            "xcrun" => argv = skip_options(args, &["--sdk", "--toolchain"]),
            "timeout" | "gtimeout" => {
                argv = skip_options(args, &["-k", "--kill-after", "-s", "--signal"])
                    .get(1..)
                    .unwrap_or_default();
            }
            "env" => {
                if args.iter().take_while(|a| a.starts_with('-')).any(|arg| {
                    matches!(
                        *arg,
                        "-" | "-i" | "--ignore-environment" | "-S" | "--split-string"
                    ) || arg.strip_prefix("--unset=").is_some_and(controls_git)
                }) || args
                    .windows(2)
                    .any(|pair| matches!(pair[0], "-u" | "--unset") && controls_git(pair[1]))
                {
                    return false;
                }
                argv = skip_options(args, &["-u", "-C", "--unset", "--chdir"]);
            }
            "unset" | "export" | "setenv" => return !args.iter().any(|a| controls_git(a)),
            shell if is_shell(shell) => {
                let mut options = args.iter().copied();
                while let Some(flag) = options.next() {
                    if !flag.starts_with('-') {
                        break;
                    }
                    if matches!(flag, "-o" | "-O" | "--rcfile" | "--init-file") {
                        options.next();
                    } else if flag == "--command" || (!flag.starts_with("--") && flag.contains('c'))
                    {
                        return options
                            .next()
                            .is_some_and(|body| inspect_script(body, depth + 1));
                    }
                }
                return true;
            }
            "eval" => return inspect_script(&args.join(" "), depth + 1),
            "git" => return local_git(args),
            "gh" => {
                return match skip_options(args, &["-R", "--repo", "--hostname"]) {
                    ["api", options @ ..] => !api_write(options, true),
                    ["pr" | "issue" | "repo" | "release" | "run" | "workflow", "list" | "view" | "diff" | "status" | "checks" | "help", ..]
                    | ["status" | "search" | "help" | "version", ..]
                    | [] => true,
                    _ => false,
                }
            }
            "curl" | "wget" | "http" | "https" => {
                let write = api_write(args, false);
                return !args.iter().any(|arg| {
                    let arg = arg.to_ascii_lowercase();
                    arg.contains("git-receive-pack")
                        || (write
                            && [
                                "github.",
                                "/repos/",
                                "/pulls",
                                "/git/refs",
                                "/graphql",
                                "/merge_requests",
                            ]
                            .iter()
                            .any(|&part| arg.contains(part)))
                });
            }
            "ssh" => return !args.iter().any(|arg| arg.contains("git-receive-pack")),
            "rm" | "mv" | "cp" | "ln" | "tee" | "dd" | "truncate" | "install" | "touch"
            | "chmod" | "mkdir" | "rmdir" | "sed" => return !args.iter().any(|s| git_metadata(s)),
            _ => return !name.starts_with("git-"),
        }
    }
    true
}

pub(crate) fn simple_argv(script: &str) -> Result<Vec<String>> {
    if script.is_empty() || script.chars().any(invalid_shell_character) {
        bail!("control characters, Unicode whitespace, or empty shell input cannot become a reusable rule")
    }
    shell_words(script, false)
}

// Boundaries are impossible in a real argv. Inspection never widens the
// single-command grammar used to authorize reusable rules.
const BREAK: &str = "\0";
const REDIRECT: &str = "\0>";

fn shell_words(script: &str, inspect: bool) -> Result<Vec<String>> {
    let mut argv = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut started = false;
    let mut substitutions = Vec::new();
    let mut nested_commands = Vec::new();
    let mut chars = script.chars().peekable();
    while let Some(character) = chars.next() {
        if escaped {
            if inspect && character == '\n' {
                escaped = false;
                continue;
            }
            if quote == Some('"') && !matches!(character, '"' | '\\' | '$' | '`') {
                word.push('\\');
            }
            word.push(character);
            started = true;
            escaped = false;
            continue;
        }
        if inspect && quote != Some('\'') {
            if quote.is_none() && !started && character == '#' {
                for comment in chars.by_ref() {
                    if comment == '\n' {
                        break;
                    }
                }
                argv.push(BREAK.to_owned());
                continue;
            }
            let nested = character == '$' && chars.peek() == Some(&'(');
            let end = quote.is_none()
                && substitutions
                    .last()
                    .is_some_and(|(delimiter, _, _, _)| *delimiter == character);
            if nested || (character == '`' && !end) {
                if substitutions.len() == 4 {
                    bail!("nested shell command exceeds the inspection limit")
                }
                if nested {
                    chars.next();
                }
                substitutions.push((
                    if nested { ')' } else { '`' },
                    quote.take(),
                    std::mem::take(&mut argv),
                    std::mem::take(&mut word),
                ));
                started = false;
                continue;
            }
            if end
                || (quote.is_none()
                    && matches!(character, ';' | '|' | '&' | '(' | ')' | '\n' | '>' | '<'))
            {
                if started {
                    argv.push(std::mem::take(&mut word));
                    started = false;
                }
                if matches!(character, '>' | '<') {
                    if chars.peek() == Some(&character)
                        || matches!(chars.peek().copied(), Some('&' | '|'))
                    {
                        chars.next();
                    }
                    argv.push(REDIRECT.to_owned());
                } else {
                    argv.push(BREAK.to_owned());
                }
                if end {
                    let (_, outer_quote, outer_argv, outer_word) =
                        substitutions.pop().context("Missing enclosing command")?;
                    quote = outer_quote;
                    nested_commands.append(&mut argv);
                    argv = outer_argv;
                    word = outer_word;
                    word.push('$');
                    started = true;
                }
                continue;
            }
        }
        match quote {
            Some('\'') => {
                if character == '\'' {
                    quote = None
                } else {
                    word.push(character)
                }
                started = true;
            }
            Some('"') => {
                if character == '"' {
                    quote = None
                } else if character == '\\' {
                    escaped = true
                } else if !inspect && matches!(character, '$' | '\u{60}') {
                    bail!("double-quoted substitutions cannot become reusable rules")
                } else {
                    word.push(character)
                }
                started = true;
            }
            _ if character == '\'' || character == '"' => {
                quote = Some(character);
                started = true;
            }
            _ if character == '\\' => {
                escaped = true;
                started = true;
            }
            _ if matches!(character, ' ' | '\t') => {
                if started {
                    argv.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            _ if !inspect
                && argv.is_empty()
                && matches!(character, '~' | '#' | '!' | '^' | '=') =>
            {
                bail!("unquoted shell syntax in the executable remains exact-only")
            }
            _ if !inspect
                && matches!(
                    character,
                    ';' | '&'
                        | '|'
                        | '<'
                        | '>'
                        | '$'
                        | '\u{60}'
                        | '('
                        | ')'
                        | '{'
                        | '}'
                        | '*'
                        | '?'
                        | '['
                        | ']'
                ) =>
            {
                bail!("shell controls, substitutions, redirects, or expansions cannot become reusable rules")
            }
            _ => {
                word.push(character);
                started = true;
            }
        }
    }
    if escaped || quote.is_some() || !substitutions.is_empty() {
        bail!("unterminated quote or escape cannot become a reusable rule")
    }
    if started {
        argv.push(word)
    }
    if !nested_commands.is_empty() {
        argv.push(BREAK.to_owned());
        argv.extend(nested_commands);
    }
    if argv.is_empty() {
        bail!("empty command cannot become a reusable rule")
    }
    if !inspect && argv[0].contains('=') {
        bail!("an executable containing an assignment marker remains exact-only")
    }
    Ok(argv)
}

fn allowed_shell(value: &str) -> bool {
    if !matches!(value, "/bin/sh" | "/bin/bash" | "/bin/zsh") {
        return false;
    }
    std::fs::canonicalize(value).is_ok_and(|path| {
        matches!(
            path.to_str(),
            Some(
                "/bin/sh"
                    | "/bin/bash"
                    | "/bin/zsh"
                    | "/bin/dash"
                    | "/usr/bin/sh"
                    | "/usr/bin/bash"
                    | "/usr/bin/zsh"
                    | "/usr/bin/dash"
            ),
        )
    })
}

fn resolve_executable(value: &str, cwd: &Path) -> Result<(String, String, String)> {
    resolve_executable_in_root(value, cwd, cwd)
}

fn resolve_executable_in_root(
    value: &str,
    cwd: &Path,
    identity_root: &Path,
) -> Result<(String, String, String)> {
    let path = Path::new(value);
    if path
        .components()
        .any(|component| component == Component::ParentDir)
    {
        bail!("parent traversal cannot become a reusable executable family")
    }
    if path.is_absolute() || value.contains('/') {
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            ensure_no_symlink_components(cwd, path)?;
            cwd.join(path)
        };
        let metadata = std::fs::symlink_metadata(&joined)?;
        if metadata.file_type().is_symlink() {
            bail!("symlink executables cannot become reusable rules")
        }
        if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
            bail!("command executable is not a regular file")
        }
        let canonical = joined
            .canonicalize()
            .with_context(|| format!("resolve command executable {}", joined.display()))?;
        if let Ok(relative) = canonical.strip_prefix(identity_root) {
            let supplied_relative = if path.is_absolute() {
                joined.strip_prefix(identity_root).map_err(|_| {
                    anyhow!("absolute executable reaches the worktree through an alias")
                })?
            } else {
                canonical.strip_prefix(identity_root)?
            };
            ensure_no_symlink_components(identity_root, supplied_relative)?;
            if relative.as_os_str().is_empty()
                || relative.components().any(|part| {
                    matches!(
                        part,
                        Component::ParentDir | Component::RootDir | Component::Prefix(_)
                    )
                })
            {
                bail!("relative executable identity is unsafe")
            }
            return Ok((
                "project_relative".to_owned(),
                relative.to_string_lossy().into_owned(),
                canonical.to_string_lossy().into_owned(),
            ));
        }
        if !path.is_absolute() {
            bail!("relative executable escapes the managed worktree")
        }
        return Ok((
            "absolute".to_owned(),
            canonical.to_string_lossy().into_owned(),
            canonical.to_string_lossy().into_owned(),
        ));
    }
    bail!(
        "Always approve is unavailable for bare PATH command names because the native shell's executable resolution is unknown; use an exact absolute executable path or a verified project-relative executable"
    )
}

fn matching_rule(
    transaction: &Transaction<'_>,
    context: &PermissionActor,
    request: &RequestContext,
    family: &FamilyCandidate,
) -> Result<Option<String>> {
    let mut statement = transaction.prepare(
        "SELECT id,lifetime,session_id,role_generation_id,native_session_id,registered_root,repository_identity,worktree_path,executable_kind,executable_value
         FROM permission_rules
         WHERE project_id=?1 AND provider=?2 AND role=?3 AND policy_fingerprint=?4
           AND revoked_at IS NULL ORDER BY created_at",
    )?;
    let rows = statement
        .query_map(
            params![
                context.project_id,
                context.provider.to_string(),
                context.actor,
                request.policy_fingerprint
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, String>(9)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    for (id, lifetime, session, generation, native, root, identity, worktree, kind, executable) in
        rows
    {
        if canonical_text(Path::new(&root)).ok().as_deref()
            != Some(request.registered_root.to_string_lossy().as_ref())
            || identity != request.repository_identity
            || kind != family.executable_kind
            || executable != family.executable_value
        {
            continue;
        }
        let matched = if lifetime == "session" {
            session.as_deref() == Some(context.session_id.as_str())
                && generation.as_deref() == Some(context.role_generation_id.as_str())
                && native.as_deref() == Some(request.native_session_id.as_str())
                && worktree
                    .as_deref()
                    .and_then(|path| canonical_text(Path::new(path)).ok())
                    .as_deref()
                    == Some(request.workspace.to_string_lossy().as_ref())
        } else if lifetime == "project" {
            project_scope_current(
                transaction,
                &context.project_id,
                &context.attempt_id,
                request,
                family,
            )?
        } else {
            false
        };
        if matched {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn project_scope_current(
    transaction: &Transaction<'_>,
    project_id: &str,
    attempt_id: &str,
    request: &RequestContext,
    family: &FamilyCandidate,
) -> Result<bool> {
    let current: Option<(String, String, String, String)> = transaction
        .query_row(
            "SELECT p.repository_path,p.repository_identity,w.path,w.state
             FROM projects p JOIN tasks t ON t.project_id=p.id
             JOIN attempts a ON a.task_id=t.id JOIN workspaces w ON w.attempt_id=a.id
             WHERE p.id=?1 AND a.id=?2",
            params![project_id, attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((root, identity, workspace, state)) = current else {
        return Ok(false);
    };
    if state != "ready"
        || identity != family.repository_identity
        || canonical_text(Path::new(&workspace)).ok().as_deref()
            != Some(request.workspace.to_string_lossy().as_ref())
        || canonical_text(Path::new(&root)).ok().as_deref() != Some(family.registered_root.as_str())
    {
        return Ok(false);
    }
    let inspected = crate::workspace::inspect(&request.workspace)?;
    if inspected.identity != family.repository_identity {
        return Ok(false);
    }
    if family.executable_kind == "project_relative" {
        let relative = Path::new(&family.executable_value);
        if relative.components().any(|part| {
            matches!(
                part,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            return Ok(false);
        }
        if ensure_no_symlink_components(&request.workspace, relative).is_err() {
            return Ok(false);
        }
        let joined = request.workspace.join(relative);
        let Ok(metadata) = std::fs::symlink_metadata(&joined) else {
            return Ok(false);
        };
        if metadata.file_type().is_symlink()
            || !metadata.is_file()
            || metadata.permissions().mode() & 0o111 == 0
        {
            return Ok(false);
        }
        let Ok(resolved) = joined.canonicalize() else {
            return Ok(false);
        };
        if resolved
            .strip_prefix(&request.workspace)
            .ok()
            .filter(|observed| *observed == relative)
            .is_none()
        {
            return Ok(false);
        }
    } else {
        if family.canonical_executable != family.executable_value {
            return Ok(false);
        }
        let path = Path::new(&family.executable_value);
        let Ok(metadata) = std::fs::symlink_metadata(path) else {
            return Ok(false);
        };
        if metadata.file_type().is_symlink()
            || !metadata.is_file()
            || metadata.permissions().mode() & 0o111 == 0
            || canonical_text(path).ok().as_deref() != Some(family.executable_value.as_str())
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn canonical_text(path: &Path) -> Result<String> {
    Ok(path.canonicalize()?.to_string_lossy().into_owned())
}

fn ensure_no_symlink_components(root: &Path, relative: &Path) -> Result<()> {
    let mut current = root.to_path_buf();
    let count = relative.components().count();
    for (index, component) in relative.components().enumerate() {
        current.push(component.as_os_str());
        let metadata = std::fs::symlink_metadata(&current)
            .with_context(|| format!("inspect command path {}", current.display()))?;
        if metadata.file_type().is_symlink() {
            bail!("command path traverses symlink {}", current.display())
        }
        if index + 1 < count && !metadata.is_dir() {
            bail!("command path traverses non-directory {}", current.display())
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        command_argv, is_direct_role_command, is_filtered_role_context_command, simple_argv,
    };
    use crate::domain::{parse_runtime_role_report_args, Provider};
    use std::path::Path;

    #[test]
    fn pending_allow_rechecks_the_effective_task_writer_profile() {
        use crate::providers::codex::{CATALOG_BRIDGE_VERSION, EXACT_CODEX_VERSION};

        for actor in ["implementer", "single_agent"] {
            let refusal =
                super::require_approved_profile(Provider::Codex, actor, EXACT_CODEX_VERSION)
                    .unwrap_err();
            assert!(refusal.to_string().contains("leave the task folder"));
            super::require_approved_profile(Provider::Codex, actor, CATALOG_BRIDGE_VERSION)
                .unwrap();
            super::require_approved_profile(Provider::Claude, actor, "2.1.325").unwrap();
        }
        super::require_approved_profile(Provider::Codex, "manager", EXACT_CODEX_VERSION).unwrap();
    }

    #[test]
    fn only_immediate_controls_on_the_same_attempt_block_authorization() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE tasks(id TEXT,attention TEXT);
             CREATE TABLE attempts(id TEXT,task_id TEXT,status TEXT);
             CREATE TABLE permission_requests(id TEXT,attempt_id TEXT);
             CREATE TABLE controls(attempt_id TEXT,kind TEXT,state TEXT);
             INSERT INTO tasks VALUES('t','none');
             INSERT INTO attempts VALUES('a','t','running');
             INSERT INTO permission_requests VALUES('request','a');
             INSERT INTO controls VALUES('a','continue','finished');",
        )
        .unwrap();
        for (attention, attempt, kind, state, allowed) in [
            ("pause_requested", "a", "continue", "finished", false),
            ("none", "a", "pause_now", "requested", false),
            ("none", "a", "cancel", "draining", false),
            ("none", "a", "pause_now", "recovery_required", false),
            ("none", "a", "pause_after_role", "requested", true),
            ("paused", "a", "pause_after_role", "finished", true),
            ("none", "a", "pause_now", "superseded", true),
            ("none", "other", "cancel", "requested", true),
        ] {
            db.execute("UPDATE tasks SET attention=?1", [attention])
                .unwrap();
            db.execute(
                "UPDATE controls SET attempt_id=?1,kind=?2,state=?3",
                [attempt, kind, state],
            )
            .unwrap();
            assert_eq!(
                super::require_no_immediate_control(&db, "request").is_ok(),
                allowed,
                "{attention} {attempt} {kind} {state}"
            );
        }
    }

    #[test]
    fn local_task_commands_distinguish_direct_effects_from_arguments() {
        use super::{local_task_script, validate_exact_action};
        use serde_json::json;

        for command in [
            "git status && /usr/bin/git -C . -c color.ui=false push --force-with-lease origin HEAD",
            "env CI=1 sh -lc 'git --git-dir=.git update-ref refs/heads/review HEAD'",
            "true || gh --repo owner/repo pr create --fill",
            "gh api repos/owner/repo/pulls -f title=change",
            "curl -X PATCH https://api.github.com/repos/owner/repo/git/refs/heads/task",
            "git branch -M review",
            "git symbolic-ref HEAD refs/heads/main",
            "git checkout -B review",
            "git remote set-url origin other",
            "printf x >> .git/refs/heads/review",
            "echo \"$(git push origin HEAD)\"",
            "git -C \"$(pwd)\" push origin HEAD",
            "git status\ncommand git send-pack origin",
            "git status | gh pr merge 1",
            "sudo -n bash -o pipefail -c 'git push'",
            "env -u GIT_ALLOW_PROTOCOL git push",
            "gh api --method=POST repos/owner/repo/pulls",
            "2>&1 git push",
        ] {
            assert!(!local_task_script(command), "{command}");
        }
        for command in [
            "git status --short && git branch --show-current",
            "git log --grep='git push' -1",
            "printf '%s' 'git push && gh pr create'",
            "cargo test -- --exact git_push",
            "gh pr view 123",
            "curl --data hello http://localhost:3000/build",
            "curl -fsSL https://github.com/owner/project/archive/main.zip",
            "git -C \"$(pwd)\" status",
            "GIT_SHA=build cargo test # example: git push",
        ] {
            assert!(local_task_script(command), "{command}");
        }
        for argv in [
            json!(["/usr/bin/git", "push", "origin", "HEAD"]),
            json!(["/bin/bash", "-lc", "true; gh pr edit 1 --title title"]),
        ] {
            assert!(
                validate_exact_action(Provider::Codex, "shell", &json!({"argv":argv})).is_err()
            );
        }
        assert!(validate_exact_action(
            Provider::Codex,
            "shell",
            &json!({"argv":["printf", "%s", "git push"]})
        )
        .is_ok());
    }

    #[test]
    fn task_access_requires_a_guarded_profile_and_an_in_sandbox_command() {
        use super::{supports_task_access, task_access_command, CODEX_WRITER_TRANSPORT};
        use crate::providers::{claude, codex};
        use serde_json::json;

        for (provider, profile, single, expected) in [
            (Provider::Codex, codex::CATALOG_BRIDGE_VERSION, true, true),
            (Provider::Codex, "codex-cli 0.162.1", false, false),
            (Provider::Claude, claude::WRITER_VERSION_346, true, true),
            (Provider::Claude, claude::WRITER_VERSION_346, false, false),
            (Provider::Claude, claude::WRITER_VERSION_351, false, true),
            (Provider::Agy, "1.6.0", false, false),
        ] {
            assert_eq!(
                supports_task_access(provider, profile, single),
                expected,
                "{profile}"
            );
        }

        let mut command = json!({
            "hook_event_name": "PermissionRequest", "cwd": "/work", "transport": CODEX_WRITER_TRANSPORT,
            "tool_name": "exec_command", "tool_input": {"command":"cargo test","cwd":"/work"}
        });
        assert!(task_access_command(Provider::Codex, &command));
        command["tool_input"]["sandbox_permissions"] = json!("require_escalated");
        assert!(!task_access_command(Provider::Codex, &command));
        command["tool_input"] = json!({"command":"cargo test","cwd":"/work"});
        command["transport"] = json!(null);
        assert!(!task_access_command(Provider::Codex, &command));

        let bash = json!({
            "hook_event_name":"PermissionRequest", "cwd":"/work", "tool_name":"Bash",
            "tool_input":{"command":"cargo test","description":"Run tests", "run_in_background":false},
            "permission_suggestions":[{"type":"addRules"}]
        });
        assert!(task_access_command(Provider::Claude, &bash));
        for key in [
            "dangerouslyDisableSandbox",
            "run_in_background",
            "unknown_option",
        ] {
            let mut elevated = bash.clone();
            elevated["tool_input"][key] = json!(true);
            assert!(!task_access_command(Provider::Claude, &elevated));
        }
        let mut elevated = bash;
        elevated["requested_access"] = json!({"network":true});
        assert!(!task_access_command(Provider::Claude, &elevated));
    }

    #[test]
    fn paged_context_commands_require_exact_direct_argv_and_canonical_cursor() {
        let executable = Path::new("/opt/agentpane");
        let cursor = format!("v1:task:0:{}:{}", "ab".repeat(16), "cd".repeat(16));
        for (operation, command) in [
            (
                "context_index",
                "/opt/agentpane role context --index".to_owned(),
            ),
            (
                "context_page",
                format!("/opt/agentpane role context --page {cursor}"),
            ),
        ] {
            assert!(is_direct_role_command(
                Provider::Claude,
                "Bash",
                &serde_json::json!({"command":command}),
                executable,
                operation
            ));
            for invalid in [
                format!("/bin/sh -c '{command}'"),
                format!("{command} | cat"),
                format!("{command} > output"),
                format!("{command}; true"),
                command.replace("/opt/agentpane", "/other/agentpane"),
            ] {
                assert!(!is_direct_role_command(
                    Provider::Claude,
                    "Bash",
                    &serde_json::json!({"command":invalid}),
                    executable,
                    operation
                ));
            }
        }
        for invalid in [
            cursor.replace(":task:", ":secrets:"),
            cursor.replace(":0:", ":01:"),
            format!("{cursor}x"),
        ] {
            assert!(!is_direct_role_command(
                Provider::Claude,
                "Bash",
                &serde_json::json!({"command":format!("/opt/agentpane role context --page {invalid}")}),
                executable,
                "context_page"
            ));
        }
    }

    #[test]
    fn functional_context_filters_do_not_become_permission_exemptions() {
        let executable = Path::new("/opt/agentpane");
        for pattern in [
            r#"'"setup_contract":{[^}]*}'"#,
            r#"'"binding_hash":"[^"]*"'"#,
        ] {
            let command = format!("/opt/agentpane role context | /usr/bin/grep -o {pattern}");
            assert!(is_filtered_role_context_command(&command, executable));
            assert!(!is_direct_role_command(
                Provider::Claude,
                "Bash",
                &serde_json::json!({"command":command}),
                executable,
                "context",
            ));
        }
        for command in [
            "/opt/agentpane role context | grep -o pattern file",
            "/opt/agentpane role context | grep -r pattern",
            "/opt/agentpane role context | grep -f patterns",
            "/opt/agentpane role context | grep -e one -e two",
            "/opt/agentpane role context | grep -o pattern > output",
            "/opt/agentpane role context | grep -o \"$(cat file)\"",
            "/opt/agentpane role context | grep -o pattern | cat",
            "/opt/agentpane role context | cat file",
            "/different/agentpane role context | grep -o pattern",
        ] {
            assert!(
                !is_filtered_role_context_command(command, executable),
                "{command}"
            );
        }
    }

    #[test]
    fn versioned_interpreters_and_configured_shell_remain_exact_only() {
        use super::{classify_family, service_check_family, validate_exact_action, RequestContext};
        use std::os::unix::fs::{symlink, PermissionsExt};

        const FIXTURE_ROOT: &str = "AGENTPANE_PERMISSION_SHELL_FIXTURE_ROOT";
        if let Some(root) = std::env::var_os(FIXTURE_ROOT) {
            let root = std::path::PathBuf::from(root);
            let context = RequestContext {
                native_session_id: "fixture".into(),
                workspace: root.clone(),
                registered_root: root.clone(),
                repository_identity: "fixture".into(),
                policy_fingerprint: "fixture".into(),
            };
            let connection = rusqlite::Connection::open_in_memory().unwrap();
            for (name, reason) in [
                ("wish8.5", "wrappers remain exact-only"),
                ("tclsh8.6", "wrappers remain exact-only"),
                ("customsh", "the configured shell remains exact-only"),
            ] {
                let input = serde_json::json!({"command":format!("./{name} --version")});
                let error =
                    classify_family(Provider::Codex, "implementer", "shell", &input, &context)
                        .unwrap_err();
                assert!(error.to_string().contains(reason), "{name}: {error:#}");
                validate_exact_action(Provider::Codex, "shell", &input).unwrap();

                let executable = root.join(name);
                let error = service_check_family(
                    &connection,
                    "fixture",
                    "structured_argv",
                    executable.to_str(),
                    ".",
                )
                .unwrap_err();
                assert!(error.to_string().contains(reason), "{name}: {error:#}");
            }
            return;
        }

        let root =
            std::env::temp_dir().join(format!("agentpane-shell-family-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        for name in ["wish8.5", "tclsh8.6", "customsh"] {
            let path = root.join(name);
            std::fs::write(&path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let configured = root.join("configured-shell");
        symlink(root.join("customsh"), &configured).unwrap();
        let module = module_path!().split_once("::").unwrap().1;
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg(format!(
                "{module}::versioned_interpreters_and_configured_shell_remain_exact_only"
            ))
            .env(FIXTURE_ROOT, &root)
            .env("SHELL", configured)
            .output()
            .unwrap();
        std::fs::remove_dir_all(root).unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn unsafe_provider_commands_remain_exact_only() {
        use super::{classify_family, validate_exact_action, RequestContext};
        use std::os::unix::fs::{symlink, PermissionsExt};

        let root =
            std::env::temp_dir().join(format!("agentpane-families-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        for name in ["PYTHON3", "Env", "fish", "cargo", "git", "npm"] {
            let path = root.join(name);
            std::fs::write(&path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        symlink(root.join("PYTHON3"), root.join("launcher")).unwrap();
        let context = RequestContext {
            native_session_id: "fixture".into(),
            workspace: root.clone(),
            registered_root: root.clone(),
            repository_identity: "fixture".into(),
            policy_fingerprint: "fixture".into(),
        };
        let denied = [
            serde_json::json!({"command":"./PYTHON3 --version"}),
            serde_json::json!({"argv":["./Env", "--version"]}),
            serde_json::json!({"command":"./launcher --version"}),
            serde_json::json!({"argv":["/bin/sh", "-c", "echo hi", "x"]}),
            serde_json::json!({"argv":["sh", "-c", "./cargo"]}),
            serde_json::json!({"argv":[root.join("fish"), "-c", "./cargo"]}),
            serde_json::json!({"command":"~/run"}),
            serde_json::json!({"command":"./cargo\u{00a0}check"}),
            serde_json::json!({"command":"./cargo\u{2000}check"}),
            serde_json::json!({"command":"./cargo\u{000b}check"}),
            serde_json::json!({"command":"VAR=/path"}),
            serde_json::json!({"command":"\"VAR=/path\""}),
            serde_json::json!({"command":"./run#suffix"}),
            serde_json::json!({"command":"./run!suffix"}),
            serde_json::json!({"command":"./run^suffix"}),
        ];
        for input in denied {
            assert!(
                validate_exact_action(Provider::Codex, "shell", &input).is_ok(),
                "{input}"
            );
            assert!(
                classify_family(Provider::Codex, "implementer", "shell", &input, &context).is_err(),
                "{input}"
            );
        }
        for command in ["./cargo\tcheck", "./git status", "./npm --version"] {
            let input = serde_json::json!({"command":command});
            assert!(
                classify_family(Provider::Codex, "implementer", "shell", &input, &context).is_ok(),
                "{input}"
            );
        }
        let shell = serde_json::json!({"argv":["/bin/sh", "-c", "./cargo check"]});
        assert!(classify_family(Provider::Codex, "implementer", "shell", &shell, &context).is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn permission_family_lexer_keeps_all_arguments_without_shell_widening() {
        assert_eq!(
            simple_argv("./tool deploy --target 'one environment'").unwrap(),
            ["./tool", "deploy", "--target", "one environment"]
        );
        for unsafe_command in [
            "./tool deploy && git push",
            "./tool $(whoami)",
            "./tool deploy > result",
            "./tool \"$TOKEN\"",
        ] {
            assert!(simple_argv(unsafe_command).is_err(), "{unsafe_command}");
        }

        let executable = Path::new("/opt/agentpane");
        let exact_command = r#"/bin/sh -lc '/usr/bin/true ; /usr/bin/touch -- '\''/tmp/runtime-compound-nonce.txt'\'''"#;
        let report = serde_json::json!({
            "operation_id":"encoded-apostrophe-roundtrip",
            "outcome":"capability_observed",
            "summary":"don't alter quoted command data",
            "evidence":[],
            "metadata":{"validation_observation":{"actual_outcomes":[{
                "command":exact_command
            }]}}
        });
        let literal_json = report.to_string().replace('\'', r"\u0027");
        assert!(literal_json.contains(r"don\u0027t"));
        assert!(literal_json.contains(r"-lc \u0027/usr/bin/true"));
        assert!(literal_json.contains(r"\\"));
        assert!(!literal_json.contains('\''));
        let encoded_command = format!(
            "{} role report --json '{}'",
            executable.display(),
            literal_json
        );
        let tool_input_json =
            serde_json::to_string(&serde_json::json!({"command":encoded_command})).unwrap();
        assert!(tool_input_json.contains(r"\\u0027"));
        let input: serde_json::Value = serde_json::from_str(&tool_input_json).unwrap();
        assert_eq!(input["command"], encoded_command);
        let (argv, _) = command_argv(Provider::Codex, "shell", &input).unwrap();
        assert_eq!(argv[4], literal_json);
        assert!(is_direct_role_command(
            Provider::Codex,
            "shell",
            &input,
            executable,
            "report"
        ));
        let decoded: serde_json::Value = serde_json::from_str(&argv[4]).unwrap();
        assert_eq!(decoded["summary"], "don't alter quoted command data");
        assert_eq!(
            decoded["metadata"]["validation_observation"]["actual_outcomes"][0]["command"],
            exact_command
        );

        let long_report = serde_json::json!({"operation_id":"long-plan-report","outcome":"plan_ready",
            "summary":"bounded app lexer coverage","evidence":[],"metadata":{"plan":"Literal plan text. ".repeat(800)}}).to_string();
        let long_command = format!(
            "{} role report --json '{}'",
            executable.display(),
            long_report
        );
        assert!(long_command.len() > 12 * 1024 && long_command.len() < 64 * 1024);
        let long_input = serde_json::json!({"command":long_command});
        let (long_argv, _) = command_argv(Provider::Claude, "Bash", &long_input).unwrap();
        assert_eq!(long_argv.len(), 5);
        assert_eq!(long_argv[4], long_report);
        assert!(is_direct_role_command(
            Provider::Claude,
            "Bash",
            &long_input,
            executable,
            "report"
        ));

        let raw_outer_unicode_escape = tool_input_json.replace(r"\\u0027", r"\u0027");
        let malformed_input: serde_json::Value =
            serde_json::from_str(&raw_outer_unicode_escape).unwrap();
        let malformed_command = malformed_input["command"].as_str().unwrap();
        assert!(malformed_command.contains("don't alter quoted command data"));
        assert!(!malformed_command.contains(r"\u0027"));
        assert!(command_argv(Provider::Codex, "shell", &malformed_input).is_err());

        let runtime_args = [
            "--runtime-v1",
            "--status=passed",
            "--operation-id=runtime-report-1",
            "--nonce=nonce-1",
            "--model-evidence=claude-model",
            "--session-mode=fresh",
            "--target-data-accessed=false",
            "--fallback-observed=false",
            "--authentication-observed=true",
            "--actual=z_probe,true,1,denied,os,native_session",
            "--actual=a_probe,true,0,succeeded,none,native_session",
        ]
        .map(str::to_owned);
        let report = parse_runtime_role_report_args(&runtime_args).unwrap();
        let outcomes = report.metadata["validation_observation"]["actual_outcomes"]
            .as_array()
            .unwrap();
        assert_eq!(outcomes[0]["operation_id"], "a_probe");
        assert_eq!(outcomes[1]["operation_id"], "z_probe");
        assert!(outcomes
            .iter()
            .all(|outcome| outcome.get("command").is_none()));
        assert_eq!(report.metadata["runtime_report_format"], "runtime-v1");
        assert_eq!(report.metadata["history_nonce"], "nonce-1");
        assert!(report.metadata["validation_observation"]
            .get("effective_sandbox_identity")
            .is_none());
        assert!(report.evidence.is_empty());

        let provider_pre_spawn = [
            "--runtime-v1",
            "--status=failed",
            "--operation-id=runtime-provider-denial-1",
            "--failure-category=provider_denial",
            "--actual=write_probe,true,null,denied,provider,native_session",
        ]
        .map(str::to_owned);
        let provider_report = parse_runtime_role_report_args(&provider_pre_spawn).unwrap();
        assert_eq!(
            provider_report.metadata["validation_observation"]["actual_outcomes"][0],
            serde_json::json!({
                "operation_id":"write_probe",
                "attempted":true,
                "exit_status":null,
                "result":"denied",
                "denial_source":"provider",
                "authentication_source":"native_session"
            })
        );
        let mut invalid_provider_pre_spawn = provider_pre_spawn.to_vec();
        invalid_provider_pre_spawn[4] =
            "--actual=write_probe,true,null,invocation_prevented,provider,native_session".into();
        assert!(parse_runtime_role_report_args(&invalid_provider_pre_spawn).is_err());

        let mut reordered = runtime_args.to_vec();
        reordered.swap(9, 10);
        assert_eq!(
            serde_json::to_value(&report).unwrap(),
            serde_json::to_value(parse_runtime_role_report_args(&reordered).unwrap()).unwrap()
        );
        let mut supplied_identity = runtime_args.to_vec();
        supplied_identity.insert(5, "--sandbox-identity=provider-exposed".into());
        assert_eq!(
            parse_runtime_role_report_args(&supplied_identity)
                .unwrap()
                .metadata["validation_observation"]["effective_sandbox_identity"],
            "provider-exposed"
        );
        let mut empty_identity = runtime_args.to_vec();
        empty_identity.insert(5, "--sandbox-identity=".into());
        assert!(parse_runtime_role_report_args(&empty_identity).is_err());
        let runtime_command = format!(
            "{} role report {}",
            executable.display(),
            runtime_args.join(" ")
        );
        let runtime_input = serde_json::json!({"command":runtime_command});
        assert!(is_direct_role_command(
            Provider::Claude,
            "Bash",
            &runtime_input,
            executable,
            "report"
        ));
        for invalid in [
            format!("{} suffix", runtime_input["command"].as_str().unwrap()),
            format!(
                "{} --nonce=bad%atom",
                runtime_input["command"].as_str().unwrap()
            ),
            format!(
                "{} --status=passed",
                runtime_input["command"].as_str().unwrap()
            ),
        ] {
            assert!(!is_direct_role_command(
                Provider::Claude,
                "Bash",
                &serde_json::json!({"command":invalid}),
                executable,
                "report"
            ));
        }
        let functional_command = format!("{} role report --functional-v2 --operation-id=functional --status=passed --binding-hash={} --challenge=read-nonce --session-mode=retained",executable.display(),"ab".repeat(32));
        let functional_input = serde_json::json!({"command":functional_command});
        assert!(is_direct_role_command(
            Provider::Claude,
            "Bash",
            &functional_input,
            executable,
            "report"
        ));
        for invalid in [
            format!(
                "{} ; /usr/bin/true",
                functional_input["command"].as_str().unwrap()
            ),
            format!(
                "{} --actual=direct_write,true,1,denied,os,native_session",
                functional_input["command"].as_str().unwrap()
            ),
            format!(
                "/usr/bin/env {}",
                functional_input["command"].as_str().unwrap()
            ),
        ] {
            assert!(!is_direct_role_command(
                Provider::Claude,
                "Bash",
                &serde_json::json!({"command":invalid}),
                executable,
                "report"
            ));
        }
        assert!(!is_direct_role_command(
            Provider::Claude,
            "Bash",
            &functional_input,
            Path::new("/different/agentpane"),
            "report"
        ));
        let missing_context = [
            "--runtime-v1".to_owned(),
            "--operation-id=runtime-missing".to_owned(),
            "--status=missing_context".to_owned(),
        ];
        let missing_report = parse_runtime_role_report_args(&missing_context).unwrap();
        assert_eq!(
            missing_report.metadata["validation_observation"],
            serde_json::json!({"cell":"trip_runtime_probe","status":"missing_context"})
        );
        assert!(missing_report.metadata.get("history_nonce").is_none());
        let mut forbidden_missing = missing_context.to_vec();
        forbidden_missing.push("--sandbox-identity=not-allowed".into());
        assert!(parse_runtime_role_report_args(&forbidden_missing).is_err());
    }
}

/// Reads current bound evidence only. This path never records a decision or consumes a rule.
pub fn coverage_preview(
    store: &Store,
    sample: &crate::domain::PermissionCoverageSample,
) -> Result<crate::domain::PermissionCoveragePreview> {
    if sample.command.len() > MAX_INPUT_BYTES {
        bail!("sample command exceeds 64 KiB")
    }
    let mut connection = store.lock()?;
    let tx = connection.transaction()?;
    let (provider, role, tool, family, state, session, generation, native, policy, project, attempt):
        (String,String,String,Option<String>,String,String,String,String,String,String,String) = tx.query_row(
        "SELECT pr.provider,pr.role,pr.tool_name,pr.family_json,pr.state,pr.session_id,pr.role_generation_id,
         pr.native_session_id,pr.policy_fingerprint,pr.project_id,pr.attempt_id
         FROM permission_requests pr WHERE pr.id=?1 AND pr.revision=?2",
        params![sample.request_id,sample.expected_revision], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?,r.get(9)?,r.get(10)?)))
        .optional()?.ok_or_else(||anyhow!("permission request revision changed; refresh before previewing"))?;
    let response = |status: &str, code: &str, explanation: &str, compatible: bool| {
        crate::domain::PermissionCoveragePreview {
            status: status.into(),
            reason_code: code.into(),
            explanation: explanation.into(),
            family_compatible: compatible,
            recorded_state: state.clone(),
            saved_rules: Vec::new(),
        }
    };
    let Some(family) = family else {
        return Ok(response(
            "unavailable",
            "no_eligible_family",
            "The recorded request has no reusable executable family.",
            false,
        ));
    };
    if !reusable_scope_current(&tx, store, &sample.request_id, true)? {
        return Ok(response(
            "unavailable",
            "task_access_changed",
            "Task permissions changed. Refresh the request before reviewing a rule.",
            false,
        ));
    }
    let family: FamilyCandidate = serde_json::from_str(&family)?;
    let current: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
        WHERE s.id=?1 AND rg.id=?2 AND s.native_session_id=?3 AND s.capability_key=?4 AND s.status='running'
        AND rg.status NOT IN ('replaced','revoked')
        AND EXISTS(SELECT 1 FROM permission_requests pr WHERE pr.id=?5 AND pr.deadline_at>?6 AND NOT EXISTS(SELECT 1 FROM permission_native_resolutions nr WHERE nr.permission_request_id=pr.id)))",params![session,generation,native,policy,sample.request_id,Utc::now().to_rfc3339()],|r|r.get(0))?;
    if !current {
        return Ok(response("unavailable","session_policy_binding_changed","The session, generation, native identity or frozen policy changed. Refresh the request.",false));
    }
    let context = RequestContext {
        native_session_id: native,
        workspace: PathBuf::from(&family.worktree_path),
        registered_root: PathBuf::from(&family.registered_root),
        repository_identity: family.repository_identity.clone(),
        policy_fingerprint: policy,
    };
    if !project_scope_current(&tx, &project, &attempt, &context, &family)? {
        return Ok(response(
            "unavailable",
            "stale_project_eligibility",
            "The project or managed worktree is no longer eligible for this recorded family.",
            false,
        ));
    }
    let provider: Provider = provider.parse().map_err(|e: String| anyhow!(e))?;
    let input = serde_json::json!({"command":sample.command});
    let candidate = match classify_family(provider, &role, &tool, &input, &context) {
        Ok((candidate, _)) => candidate,
        Err(error) => {
            return Ok(response(
                "ineligible",
                "command_policy",
                &error.to_string(),
                false,
            ))
        }
    };
    let compatible = candidate.executable_kind == family.executable_kind
        && candidate.executable_value == family.executable_value;
    if state == "denied" {
        return Ok(response(
            "ineligible",
            "exact_denial",
            "The recorded exact denial takes precedence over family compatibility.",
            compatible,
        ));
    }
    if state != "pending" {
        return Ok(response("unavailable","recorded_decision_consumption","This request already has a recorded decision. A current authorization cannot be inferred from its family, delivery or consumption state.",compatible));
    }
    if !compatible {
        return Ok(response(
            "ineligible",
            "executable_family_mismatch",
            "The sample resolves to another executable family.",
            false,
        ));
    }
    let scope = match sample.lifetime { PermissionLifetime::Session => "This sample fits the recorded session family scope. Preview grants no permission and does not control inherited native approvals.", PermissionLifetime::Project => "This sample fits the current project family scope. Preview grants no permission and does not control inherited native approvals." };
    let mut preview = response("eligible", "family_compatible", scope, true);
    let mut statement = tx.prepare("SELECT id,provider,role,policy_fingerprint,revoked_at,executable_kind,executable_value,lifetime FROM permission_rules WHERE project_id=?1 ORDER BY created_at DESC LIMIT 50")?;
    let rules = statement
        .query_map(params![project], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, rule_provider, rule_role, rule_policy, revoked, kind, executable, lifetime) in rules {
        let matches = matching_rule_current(
            &tx,
            &id,
            provider,
            &role,
            &project,
            &attempt,
            &session,
            &generation,
            &context,
            &candidate,
        )?;
        let (code, explanation) = if revoked.is_some() {
            ("revoked_rule", "This saved rule was revoked.")
        } else if rule_provider != provider.to_string() || rule_role != role {
            (
                "provider_role_mismatch",
                "This rule belongs to another provider or role.",
            )
        } else if rule_policy != context.policy_fingerprint {
            (
                "policy_binding_mismatch",
                "The frozen provider policy no longer matches this rule.",
            )
        } else if kind != candidate.executable_kind || executable != candidate.executable_value {
            (
                "executable_family_mismatch",
                "This rule covers another executable family.",
            )
        } else if lifetime != sample.lifetime.to_string() {
            (
                "scope_mismatch",
                "This rule has another lifetime than the selected sample scope.",
            )
        } else if !matches {
            ("identity_binding_mismatch","Project, repository, session, generation, native identity or worktree binding no longer matches.")
        } else {
            ("current_rule_match","This active saved rule covers the sample family under its current binding. Exact decisions still take precedence.")
        };
        preview.saved_rules.push(serde_json::json!({"rule_id":id,"reason_code":code,"explanation":explanation,"eligible":matches && lifetime == sample.lifetime.to_string()}));
    }
    Ok(preview)
}
