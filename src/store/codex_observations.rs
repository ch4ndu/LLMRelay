use super::{
    Store, OBSERVED_CURRENT_ATTEMPT_SQL, OBSERVED_EFFECTIVE_GENERATION_SQL,
    PROVIDER_FAILURE_COOLDOWN_SECONDS,
};
use crate::domain::{LaunchConfig, NativeTurnFailureKind};
use anyhow::{anyhow, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::Path;

const CODEX_CAPACITY_EVENT: &str = "provider.codex_capacity_observed";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, serde::Deserialize)]
pub(crate) struct CodexCapacityBinding {
    pub(crate) session_id: String,
    pub(crate) role_generation_id: String,
    pub(crate) attempt_id: String,
    pub(crate) accepted_hook_id: String,
    transcript_epoch: String,
    native_session_id: String,
    process_identity_json: String,
    cwd: String,
    launch_cwd: String,
    hook_cwd: String,
    turn_id: String,
    invocation_start: i64,
}

impl CodexCapacityBinding {
    fn audit_id(&self) -> Result<String> {
        Ok(format!(
            "codex-capacity:{}",
            hex::encode(Sha256::digest(serde_json::to_vec(self)?))
        ))
    }

    fn is_live(&self, processes: &crate::supervisor::ProcessSnapshot) -> bool {
        matches!(processes, crate::supervisor::ProcessSnapshot::Read(live) if live.iter().any(|process|
            process.session_id == self.session_id
                && process.owner.is_role_generation(&self.role_generation_id)
                && process.transcript_epoch == self.transcript_epoch
                && process.process_identity_json == self.process_identity_json))
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct CodexCapacityCandidate {
    pub(super) binding: CodexCapacityBinding,
    pub(super) hook_frontier: i64,
    transcript_path: std::path::PathBuf,
}

#[derive(Serialize, serde::Deserialize)]
struct CodexCapacityObservation {
    binding: CodexCapacityBinding,
    hook_frontier: i64,
    source: crate::providers::codex::CapacityFileIdentity,
    error_kind: crate::providers::codex::CapacityFailureKind,
}

fn codex_capacity_candidate(
    connection: &Connection,
    session_id: &str,
    frontier: Option<i64>,
) -> Result<Option<CodexCapacityCandidate>> {
    codex_history_candidate(connection, session_id, frontier, false)
}

fn codex_history_candidate(
    connection: &Connection,
    session_id: &str,
    frontier: Option<i64>,
    observe_usage: bool,
) -> Result<Option<CodexCapacityCandidate>> {
    let candidate = connection.query_row(
        &format!("WITH {}, frontier AS (
           SELECT COALESCE(?2,MAX(hook_rowid)) AS hook_rowid FROM current_hooks)
         SELECT s.role_generation_id,a.id,s.transcript_epoch,s.native_session_id,s.process_identity_json,
                COALESCE((SELECT path FROM workspaces WHERE attempt_id=a.id),p.repository_path),
                accepted.id,json_extract(accepted.payload_json,'$.cwd'),
                json_extract(accepted.payload_json,'$.turn_id'),
                json_extract(accepted.payload_json,'$.transcript_path'),
                (SELECT hook_rowid FROM invocation_start),frontier.hook_rowid,s.launch_config_json,rg.role
         FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
         JOIN attempts a ON a.id=rg.attempt_id JOIN tasks t ON t.id=a.task_id
         JOIN projects p ON p.id=t.project_id CROSS JOIN accepted CROSS JOIN frontier
         WHERE s.id=?1 AND s.provider='codex' AND rg.provider='codex'
           AND s.status='running' AND rg.status='running' AND s.exit_json IS NULL
           AND s.executable_version=?4 AND s.process_identity_json IS NOT NULL
           AND {OBSERVED_CURRENT_ATTEMPT_SQL} AND {OBSERVED_EFFECTIVE_GENERATION_SQL}
           AND json_type(accepted.payload_json,'$.session_id')='text'
           AND json_extract(accepted.payload_json,'$.session_id')=s.native_session_id
           AND json_type(accepted.payload_json,'$.cwd')='text'
           AND json_type(accepted.payload_json,'$.turn_id')='text'
           AND length(json_extract(accepted.payload_json,'$.turn_id')) BETWEEN 1 AND 128
           AND json_type(accepted.payload_json,'$.transcript_path')='text'
           AND frontier.hook_rowid>=accepted.hook_rowid
           AND NOT EXISTS(SELECT 1 FROM current_hooks h WHERE h.event_name IN ('SessionStart','SessionEnd'))
           AND (?3 OR NOT EXISTS(SELECT 1 FROM current_hooks h WHERE
             h.hook_rowid>accepted.hook_rowid
                 AND json_type(h.payload_json,'$.turn_id')='text'
                 AND json_extract(h.payload_json,'$.turn_id')=json_extract(accepted.payload_json,'$.turn_id')
                 AND (h.event_name IN ('Stop','Interrupt')
                   OR (h.hook_rowid>frontier.hook_rowid AND h.event_name IN
                       ('PreToolUse','PostToolUse','PermissionRequest','SubagentStart','SubagentStop')))))",
            crate::workflow::CURRENT_TURN_HOOKS_SQL),
        params![session_id, frontier, observe_usage, crate::providers::codex::EXACT_CODEX_VERSION],
        |row| {
            Ok((
                CodexCapacityCandidate {
                    binding: CodexCapacityBinding {
                        session_id: session_id.to_owned(),
                        role_generation_id: row.get(0)?,
                        attempt_id: row.get(1)?,
                        transcript_epoch: row.get(2)?,
                        native_session_id: row.get(3)?,
                        process_identity_json: row.get(4)?,
                        cwd: row.get(5)?,
                        accepted_hook_id: row.get(6)?,
                        hook_cwd: row.get(7)?,
                        turn_id: row.get(8)?,
                        invocation_start: row.get(10)?,
                        launch_cwd: String::new(),
                    },
                    transcript_path: std::path::PathBuf::from(row.get::<_, String>(9)?),
                    hook_frontier: row.get(11)?,
                },
                row.get::<_, String>(12)?,
                row.get::<_, String>(13)?,
            ))
        },
    ).optional()?;
    let Some((mut candidate, launch, role)) = candidate else {
        return Ok(None);
    };
    let Ok(launch) = serde_json::from_str::<LaunchConfig>(&launch) else {
        return Ok(None);
    };
    let Some(binding) = launch.compatibility.as_ref() else {
        return Ok(None);
    };
    let Ok(admitted) = crate::provider_compatibility::BundleSet::embedded().resolve(
        crate::domain::Provider::Codex,
        crate::providers::codex::EXACT_CODEX_VERSION,
        launch.role,
    ) else {
        return Ok(None);
    };
    if launch.provider != crate::domain::Provider::Codex
        || launch.role.to_string() != role
        || launch.executable_version != crate::providers::codex::EXACT_CODEX_VERSION
        || crate::provider_compatibility::AuthorityBinding::from(binding)
            != crate::provider_compatibility::AuthorityBinding::from(&admitted)
        || uuid::Uuid::parse_str(&candidate.binding.native_session_id).is_err()
    {
        return Ok(None);
    }
    candidate.binding.launch_cwd = launch.cwd.to_string_lossy().into_owned();
    if [
        &candidate.binding.cwd,
        &candidate.binding.launch_cwd,
        &candidate.binding.hook_cwd,
        &candidate.binding.process_identity_json,
        &candidate.binding.turn_id,
    ]
    .iter()
    .any(|text| text.trim().is_empty() || text.len() > 4096 || text.contains('\0'))
        || candidate.transcript_path.as_os_str().len() > 4096
    {
        return Ok(None);
    }
    Ok(Some(candidate))
}

impl Store {
    pub(crate) fn read_codex_capacity(
        &self,
        root: &Path,
        processes: &crate::supervisor::ProcessSnapshot,
    ) -> Result<
        Vec<(
            CodexCapacityCandidate,
            crate::providers::codex::CapacityHistoryFailure,
        )>,
    > {
        let crate::supervisor::ProcessSnapshot::Read(live) = processes else {
            return Ok(Vec::new());
        };
        let candidates = {
            let connection = self.lock()?;
            let mut candidates = Vec::new();
            for process in live {
                let Some(candidate) =
                    codex_capacity_candidate(&connection, &process.session_id, None)?
                else {
                    continue;
                };
                let recorded: bool = connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM audit_events WHERE id=?1)",
                    params![candidate.binding.audit_id()?],
                    |row| row.get(0),
                )?;
                if candidate.binding.is_live(processes) && !recorded {
                    candidates.push(candidate);
                }
            }
            candidates
        };
        Ok(candidates
            .into_iter()
            .filter_map(|candidate| {
                let binding = &candidate.binding;
                let cwd = std::fs::canonicalize(&binding.cwd).ok()?;
                if std::fs::canonicalize(&binding.launch_cwd).ok()? != cwd
                    || std::fs::canonicalize(&binding.hook_cwd).ok()? != cwd
                {
                    return None;
                }
                let source = crate::providers::codex::read_capacity_history(
                    root,
                    &candidate.transcript_path,
                    &binding.native_session_id,
                    &binding.turn_id,
                    &cwd,
                )?;
                Some((candidate, source))
            })
            .collect())
    }

    pub(crate) fn record_codex_capacity(
        &self,
        candidate: &CodexCapacityCandidate,
        source: &crate::providers::codex::CapacityHistoryFailure,
        processes: &crate::supervisor::ProcessSnapshot,
    ) -> Result<()> {
        if !candidate.binding.is_live(processes) {
            return Ok(());
        }
        let mut connection = self.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = codex_capacity_candidate(
            &transaction,
            &candidate.binding.session_id,
            Some(candidate.hook_frontier),
        )?;
        if current.as_ref() == Some(candidate) {
            let id = candidate.binding.audit_id()?;
            let observation = CodexCapacityObservation {
                binding: candidate.binding.clone(),
                hook_frontier: candidate.hook_frontier,
                source: source.identity.clone(),
                error_kind: source.kind,
            };
            // The frontier orders activity, but is excluded from identity so a
            // retired binding can never acquire a fresh observation frontier.
            let inserted = transaction.execute(
                "INSERT OR IGNORE INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                 VALUES(?1,?1,'service',?2,'session',?3,?4,?5)",
                params![
                    id, CODEX_CAPACITY_EVENT, candidate.binding.session_id,
                    serde_json::to_string(&observation)?, Utc::now().to_rfc3339()
                ],
            )?;
            if inserted == 1 {
                let now = Utc::now();
                let kind = source.kind.failure_kind();
                let expires_at = kind.app_cooldown().then(|| {
                    (now + chrono::Duration::seconds(PROVIDER_FAILURE_COOLDOWN_SECONDS))
                        .to_rfc3339()
                });
                transaction.execute(
                    "INSERT INTO provider_failure_holds(id,attempt_id,role_generation_id,session_id,
                        transcript_epoch,accepted_hook_event_id,source,history_observation_id,
                        failure_kind,attribution,created_at,expires_at,state)
                     VALUES(?1,?2,?3,?4,?5,?6,'codex_history',?7,?8,'accepted_turn_history',?9,?10,'active')",
                    params![uuid::Uuid::new_v4().to_string(), candidate.binding.attempt_id,
                        candidate.binding.role_generation_id, candidate.binding.session_id,
                        candidate.binding.transcript_epoch, candidate.binding.accepted_hook_id,
                        id, kind.as_str(), now.to_rfc3339(), expires_at],
                )?;
            }
        }
        transaction.commit()?;
        Ok(())
    }
}

pub(super) const CODEX_CAPACITY_AUDITS_SQL: &str =
    "SELECT id,detail_json FROM audit_events INDEXED BY audit_events_entity
    WHERE entity_kind='session' AND entity_id=?1 AND actor_kind='service'
      AND event_code='provider.codex_capacity_observed' AND length(detail_json)<=32768";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CodexUsageCandidate {
    binding: CodexCapacityBinding,
    task_id: String,
    transcript_path: std::path::PathBuf,
    pub(super) canonical_cwd: std::path::PathBuf,
    pub(super) cwd_identity: (u64, u64),
}

fn codex_usage_candidate(
    connection: &Connection,
    session_id: &str,
) -> Result<Option<CodexUsageCandidate>> {
    use std::os::unix::fs::MetadataExt;
    let Some(candidate) = codex_history_candidate(connection, session_id, None, true)? else {
        return Ok(None);
    };
    let binding = candidate.binding;
    if !crate::providers::codex::valid_usage_id(&binding.native_session_id)
        || !crate::providers::codex::valid_usage_id(&binding.turn_id)
    {
        return Ok(None);
    }
    let Ok(cwd) = std::fs::canonicalize(&binding.cwd) else {
        return Ok(None);
    };
    let Ok(cwd_metadata) = std::fs::metadata(&cwd) else {
        return Ok(None);
    };
    if !cwd_metadata.is_dir() {
        return Ok(None);
    }
    if std::fs::canonicalize(&binding.launch_cwd).ok().as_ref() != Some(&cwd)
        || std::fs::canonicalize(&binding.hook_cwd).ok().as_ref() != Some(&cwd)
    {
        return Ok(None);
    }
    let task_id = connection.query_row(
        "SELECT task_id FROM attempts WHERE id=?1",
        params![binding.attempt_id],
        |row| row.get(0),
    )?;
    Ok(Some(CodexUsageCandidate {
        binding,
        task_id,
        transcript_path: candidate.transcript_path,
        canonical_cwd: cwd,
        cwd_identity: (cwd_metadata.dev(), cwd_metadata.ino()),
    }))
}

impl Store {
    pub(crate) fn read_codex_usage(
        &self,
        root: &Path,
        processes: &crate::supervisor::ProcessSnapshot,
    ) -> Result<
        Vec<(
            CodexUsageCandidate,
            crate::providers::codex::UsageHistoryRead,
        )>,
    > {
        let mut candidates = Vec::new();
        {
            let connection = self.lock()?;
            if let crate::supervisor::ProcessSnapshot::Read(live) = processes {
                for process in live {
                    if let Some(candidate) =
                        codex_usage_candidate(&connection, &process.session_id)?
                    {
                        if candidate.binding.is_live(processes) {
                            candidates.push(candidate);
                        }
                    }
                }
            }
        }
        let cached = {
            let mut cache = self
                .codex_usage_cache
                .lock()
                .map_err(|_| anyhow!("Codex usage cache is poisoned"))?;
            cache.retain(|_, (binding, _)| candidates.contains(binding));
            cache.clone()
        };
        let mut observations = Vec::new();
        for candidate in candidates {
            let binding = &candidate.binding;
            let previous = cached
                .get(&binding.session_id)
                .filter(|(old, _)| old == &candidate)
                .map(|(_, identity)| identity);
            match crate::providers::codex::read_usage_history(
                root,
                &candidate.transcript_path,
                &binding.native_session_id,
                &binding.turn_id,
                &candidate.canonical_cwd,
                previous,
            ) {
                Some(crate::providers::codex::UsageHistoryRead::Unchanged) => {}
                Some(observed) => observations.push((candidate, observed)),
                None => {
                    self.codex_usage_cache
                        .lock()
                        .map_err(|_| anyhow!("Codex usage cache is poisoned"))?
                        .remove(&binding.session_id);
                }
            }
        }
        Ok(observations)
    }

    pub(crate) fn record_codex_usage(
        &self,
        root: &Path,
        candidate: &CodexUsageCandidate,
        observed: &crate::providers::codex::UsageHistoryRead,
        processes: &crate::supervisor::ProcessSnapshot,
    ) -> Result<()> {
        let crate::providers::codex::UsageHistoryRead::Observed {
            identity,
            responses,
        } = observed
        else {
            return Ok(());
        };
        let binding = &candidate.binding;
        if !binding.is_live(processes) {
            return Ok(());
        }
        let mut connection = self.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if codex_usage_candidate(&transaction, &binding.session_id)?.as_ref() != Some(candidate)
            || crate::providers::codex::usage_history_identity(root, &candidate.transcript_path)
                .as_ref()
                != Some(identity)
        {
            return Ok(());
        }
        let source = serde_json::to_string(identity)?;
        let now = Utc::now().to_rfc3339();
        let owner = serde_json::to_string(&serde_json::json!({"task_id":candidate.task_id,
            "session_id":binding.session_id,"accepted_hook_event_id":binding.accepted_hook_id}))?;
        for response in responses {
            let counters = &response.counters;
            let existing: Option<bool> = transaction.query_row(
                "SELECT task_id=?4 AND attempt_id=?5 AND role_generation_id=?6 AND session_id=?7
                    AND transcript_epoch=?8 AND invocation_start=?9 AND accepted_hook_event_id=?10
                    AND input_tokens=?11 AND cached_input_tokens=?12 AND cache_write_input_tokens IS ?13
                    AND output_tokens=?14 AND reasoning_output_tokens=?15 AND total_tokens=?16
                    AND source_version=?17 AND contract_revision=?18
                 FROM codex_usage_observations WHERE provider='codex' AND native_thread_id=?1
                    AND native_turn_id=?2 AND response_id=?3",
                params![binding.native_session_id, binding.turn_id, response.response_id, candidate.task_id,
                    binding.attempt_id, binding.role_generation_id, binding.session_id, binding.transcript_epoch,
                    binding.invocation_start, binding.accepted_hook_id, counters.input_tokens, counters.cached_input_tokens,
                    counters.cache_write_input_tokens, counters.output_tokens, counters.reasoning_output_tokens,
                    counters.total_tokens, crate::providers::codex::SOURCE_VERSION,
                    crate::providers::codex::USAGE_CONTRACT_REVISION], |row| row.get(0)
            ).optional()?;
            match existing {
                Some(true) => {}
                Some(false) => {
                    // Preserve the first owner so all conflicting owners stay
                    // unavailable after restart.
                    transaction.execute(
                        "UPDATE codex_usage_observations SET invalid=1,
                            conflict_owners_json=CASE WHEN EXISTS(SELECT 1 FROM json_each(conflict_owners_json)
                                WHERE value=json(?4)) THEN conflict_owners_json
                                ELSE json_insert(conflict_owners_json,'$[#]',json(?4)) END
                         WHERE provider='codex' AND native_thread_id=?1 AND native_turn_id=?2 AND response_id=?3",
                        params![binding.native_session_id,binding.turn_id,response.response_id,owner])?;
                }
                None => {
                    transaction.execute(
                        "INSERT INTO codex_usage_observations(provider,native_thread_id,native_turn_id,response_id,
                            task_id,attempt_id,role_generation_id,session_id,transcript_epoch,invocation_start,
                            accepted_hook_event_id,input_tokens,cached_input_tokens,cache_write_input_tokens,
                            output_tokens,reasoning_output_tokens,total_tokens,source_version,contract_revision,
                            source_identity_json,received_at)
                         VALUES('codex',?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20)",
                        params![binding.native_session_id, binding.turn_id, response.response_id, candidate.task_id,
                            binding.attempt_id, binding.role_generation_id, binding.session_id, binding.transcript_epoch,
                            binding.invocation_start, binding.accepted_hook_id, counters.input_tokens, counters.cached_input_tokens,
                            counters.cache_write_input_tokens, counters.output_tokens, counters.reasoning_output_tokens,
                            counters.total_tokens, crate::providers::codex::SOURCE_VERSION,
                            crate::providers::codex::USAGE_CONTRACT_REVISION, source, now])?;
                }
            }
        }
        transaction.commit()?;
        self.codex_usage_cache
            .lock()
            .map_err(|_| anyhow!("Codex usage cache is poisoned"))?
            .insert(
                binding.session_id.clone(),
                (candidate.clone(), identity.clone()),
            );
        Ok(())
    }
}

pub(crate) fn current_codex_capacity(
    connection: &Connection,
) -> Result<Vec<(CodexCapacityBinding, NativeTurnFailureKind)>> {
    let mut sessions = connection
        .prepare("SELECT id FROM sessions WHERE provider='codex' AND status='running'")?;
    let sessions = sessions
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut current = Vec::new();
    for session in sessions {
        if let Some((binding, _, kind)) = current_codex_capacity_for_session(connection, &session)?
        {
            current.push((binding, kind));
        }
    }
    Ok(current)
}

pub(crate) fn current_codex_capacity_for_session(
    connection: &Connection,
    session_id: &str,
) -> Result<Option<(CodexCapacityBinding, String, NativeTurnFailureKind)>> {
    let mut audits = connection.prepare(CODEX_CAPACITY_AUDITS_SQL)?;
    let rows = audits.query_map(params![session_id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (id, detail) = row?;
        let Ok(observation) = serde_json::from_str::<CodexCapacityObservation>(&detail) else {
            continue;
        };
        if observation.binding.audit_id()? != id {
            continue;
        }
        if let Some(candidate) =
            codex_capacity_candidate(connection, session_id, Some(observation.hook_frontier))?
        {
            if candidate.binding == observation.binding {
                return Ok(Some((
                    observation.binding,
                    id,
                    observation.error_kind.failure_kind(),
                )));
            }
        }
    }
    Ok(None)
}
