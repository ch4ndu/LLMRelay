use super::blocking_episodes::{
    current_block, published_progress, reconcile_audited_blocking_episodes, record_progress_reset,
};
use super::{
    at_least, provider_failure_hold_for_session, Finding, ObservationBinding, ObservationKind,
    ObservationPass, ObservationSubject, OpenObservation, Store, StoredObservation,
    UnresolvedObservation, CONFIRMATION_SPACING_SECONDS, NO_LIVE_SESSION_SECONDS,
    OBSERVED_CURRENT_ATTEMPT_SQL, OBSERVED_EFFECTIVE_GENERATION_SQL, OBSERVED_PERSON_GATE_SQL,
    QUIET_TURN_AGE_SECONDS, QUIET_TURN_UNCHANGED_SECONDS, RECURRENCE_CAP,
    SWITCH_NON_HOLD_STATES_SQL,
};
use crate::domain::RoleKind;
use anyhow::{anyhow, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::collections::BTreeSet;

pub(crate) fn open_attention_observations(connection: &Connection) -> Result<Vec<OpenObservation>> {
    let mut statement = connection.prepare(
        "SELECT id,kind,task_id,attempt_id,role,session_id,role_generation_id,source_id,
                evidence_json,uncertain,recurrence_count,last_counted_result_id,opened_at,lane_id,transcript_epoch
         FROM attention_observations WHERE state='open'
           AND (kind!='recurring_block' OR recurrence_count=2) ORDER BY opened_at,id",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, String>(8)?,
                row.get::<_, bool>(9)?,
                row.get::<_, i64>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, String>(12)?,
                row.get::<_, Option<String>>(13)?,
                row.get::<_, Option<String>>(14)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|row| {
            let kind = ObservationKind::ALL
                .into_iter()
                .find(|kind| kind.as_str() == row.1)
                .ok_or_else(|| anyhow!("unknown attention observation kind {}", row.1))?;
            let evidence: serde_json::Value = serde_json::from_str(&row.8)?;
            let current_block = if kind == ObservationKind::RecurringBlock {
                match (
                    row.3.as_deref(),
                    row.4.as_deref(),
                    row.13.as_deref(),
                    evidence["outcome"].as_str(),
                ) {
                    (Some(attempt), Some(role), Some(lane), Some(outcome)) => {
                        current_block(connection, attempt, role, lane, outcome)?.unwrap_or(false)
                    }
                    _ => false,
                }
            } else {
                false
            };
            Ok(OpenObservation {
                id: row.0,
                kind,
                task_id: row.2,
                attempt_id: row.3,
                role: row.4.and_then(|role| role.parse().ok()),
                session_id: row.5,
                role_generation_id: row.6,
                transcript_epoch: row.14,
                source_id: row.7,
                evidence,
                uncertain: row.9,
                recurrence_count: row.10,
                last_counted_result_id: row.11,
                opened_at: row.12,
                current_block,
            })
        })
        .collect()
}

impl Store {
    /// One classification pass. It writes only attention observations and their
    /// transition audits; it never holds, retries, signals or settles work.
    pub(crate) fn observe_attention(
        &self,
        now: chrono::DateTime<Utc>,
        processes: &crate::supervisor::ProcessSnapshot,
        fresh_boot: bool,
    ) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if fresh_boot {
            // Time before this boot is neither quiet nor waiting history.
            transaction.execute(
                "DELETE FROM attention_observations
                 WHERE state='candidate' AND kind!='recurring_block'",
                [],
            )?;
        }
        let pass = ObservationPass {
            transaction: &transaction,
            now,
            now_text: now.to_rfc3339(),
            processes,
        };
        pass.observe_unaccepted_processes()?;
        pass.observe_quiet_turns()?;
        pass.observe_attempts_without_live_session(&self.compatibility_bundles)?;
        pass.observe_unaccepted_guidance()?;
        pass.observe_permissions_on_exited_sessions()?;
        pass.observe_resume_failures_after_acceptance()?;
        pass.observe_busy_after_exit()?;
        pass.reconcile_blocking_episodes()?;
        pass.observe_recurring_blocks()?;
        transaction.commit()?;
        Ok(())
    }
}

impl ObservationPass<'_> {
    fn stored(&self, kind: ObservationKind, entity_key: &str) -> Result<Option<StoredObservation>> {
        Ok(self
            .transaction
            .query_row(
                "SELECT id,state,evidence_fingerprint,uncertain,observed_since,last_eligible_at,
                        confirmations
                 FROM attention_observations WHERE entity_kind=?1 AND entity_key=?2 AND kind=?3",
                params![kind.entity_kind(), entity_key, kind.as_str()],
                |row| {
                    Ok(StoredObservation {
                        id: row.get(0)?,
                        state: row.get(1)?,
                        fingerprint: row.get(2)?,
                        uncertain: row.get(3)?,
                        observed_since: row.get(4)?,
                        last_eligible_at: row.get(5)?,
                        confirmations: row.get(6)?,
                    })
                },
            )
            .optional()?)
    }

    fn unresolved(&self, kind: ObservationKind) -> Result<Vec<UnresolvedObservation>> {
        let mut statement = self.transaction.prepare(
            "SELECT attempt_id,session_id,transcript_epoch,source_id FROM attention_observations
             WHERE kind=?1 AND state IN ('candidate','open') ORDER BY id",
        )?;
        let rows = statement
            .query_map(params![kind.as_str()], |row| {
                Ok(UnresolvedObservation {
                    attempt_id: row.get(0)?,
                    session_id: row.get(1)?,
                    transcript_epoch: row.get(2)?,
                    source_id: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// `None` while the process table is unknown; otherwise whether that exact
    /// invocation's recorded root process was alive.
    fn invocation_live(
        &self,
        session_id: &str,
        generation_id: &str,
        epoch: &str,
        process_json: Option<&str>,
    ) -> Option<bool> {
        match self.processes {
            crate::supervisor::ProcessSnapshot::Unavailable => None,
            crate::supervisor::ProcessSnapshot::Read(live) => Some(live.iter().any(|invocation| {
                invocation.session_id == session_id
                    && invocation.owner.is_role_generation(generation_id)
                    && invocation.transcript_epoch == epoch
                    && Some(invocation.process_identity_json.as_str()) == process_json
            })),
        }
    }

    fn native_prompt_waiting(&self, session_id: &str) -> Result<bool> {
        Ok(crate::workflow::native_prompt(self.transaction, session_id)?.is_some())
    }

    fn audit(
        &self,
        observation_id: &str,
        event_code: &str,
        detail: serde_json::Value,
    ) -> Result<()> {
        self.transaction.execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             VALUES(?1,?2,'service',?3,'attention_observation',?4,?5,?6)",
            params![
                uuid::Uuid::new_v4().to_string(),
                uuid::Uuid::new_v4().to_string(),
                event_code,
                observation_id,
                detail.to_string(),
                self.now_text
            ],
        )?;
        Ok(())
    }

    /// Candidates confirm on distinct sweeps and are discarded the moment their
    /// evidence is interrupted; an open record ends only on positive evidence.
    pub(super) fn advance(&self, subject: ObservationSubject, finding: Finding) -> Result<()> {
        let kind = subject.kind;
        let stored = self.stored(kind, &subject.entity_key)?;
        match (stored, finding) {
            (
                stored,
                Finding::Holds {
                    fingerprint,
                    mut evidence,
                    ready,
                    unchanged_seconds,
                },
            ) => {
                if let Some(stored) = stored.as_ref().filter(|stored| stored.state == "open") {
                    if stored.uncertain || stored.fingerprint != fingerprint {
                        self.transaction.execute(
                            "UPDATE attention_observations SET uncertain=0,evidence_fingerprint=?1,
                                    evidence_json=CASE WHEN evidence_fingerprint=?1 THEN evidence_json ELSE ?2 END,
                                    last_seen_at=?3
                             WHERE id=?4",
                            params![fingerprint, evidence.to_string(), self.now_text, stored.id],
                        )?;
                    }
                    return Ok(());
                }
                let continuing = stored.as_ref().filter(|stored| {
                    stored.state == "candidate"
                        && stored.fingerprint == fingerprint
                        && at_least(&stored.observed_since, self.now, 0)
                        && stored
                            .last_eligible_at
                            .as_deref()
                            .is_none_or(|last| at_least(last, self.now, 0))
                });
                let observed_since = continuing.map_or(self.now_text.clone(), |stored| {
                    stored.observed_since.clone()
                });
                let eligible = ready
                    && unchanged_seconds
                        .is_none_or(|required| at_least(&observed_since, self.now, required));
                let (confirmations, last_eligible_at) = match (continuing, eligible) {
                    (_, false) => (0, None),
                    (Some(stored), true) => match stored.last_eligible_at.as_deref() {
                        Some(last) if !at_least(last, self.now, CONFIRMATION_SPACING_SECONDS) => {
                            (stored.confirmations, Some(last.to_owned()))
                        }
                        _ => (
                            (stored.confirmations + 1).min(kind.confirmations_required()),
                            Some(self.now_text.clone()),
                        ),
                    },
                    (None, true) => (1, Some(self.now_text.clone())),
                };
                let opens = confirmations >= kind.confirmations_required();
                if let Some(stored) = continuing {
                    if !opens
                        && stored.confirmations == confirmations
                        && stored.last_eligible_at == last_eligible_at
                    {
                        return Ok(());
                    }
                }
                if unchanged_seconds.is_some() {
                    evidence["observed_since"] = observed_since.clone().into();
                }
                let state = if opens { "open" } else { "candidate" };
                let binding = &subject.binding;
                let id = match stored {
                    Some(stored) => {
                        self.transaction.execute(
                            "UPDATE attention_observations SET state=?1,evidence_fingerprint=?2,
                                    evidence_json=?3,uncertain=0,last_seen_at=?4,observed_since=?5,
                                    last_eligible_at=?6,confirmations=?7,
                                    opened_at=CASE WHEN ?1='open' THEN ?4 ELSE NULL END,
                                    resolved_at=NULL,resolution_reason=NULL,task_id=?8,attempt_id=?9,
                                    role=?10,lane_id=?11,role_generation_id=?12,session_id=?13,
                                    transcript_epoch=?14,source_id=?15
                             WHERE id=?16",
                            params![
                                state,
                                fingerprint,
                                evidence.to_string(),
                                self.now_text,
                                observed_since,
                                last_eligible_at,
                                confirmations,
                                binding.task_id,
                                binding.attempt_id,
                                binding.role,
                                binding.lane_id,
                                binding.role_generation_id,
                                binding.session_id,
                                binding.transcript_epoch,
                                binding.source_id,
                                stored.id
                            ],
                        )?;
                        stored.id
                    }
                    None => {
                        let id = uuid::Uuid::new_v4().to_string();
                        self.transaction.execute(
                            "INSERT INTO attention_observations(id,entity_kind,entity_key,kind,task_id,
                                attempt_id,role,lane_id,role_generation_id,session_id,transcript_epoch,
                                source_id,state,evidence_fingerprint,evidence_json,first_seen_at,
                                last_seen_at,observed_since,last_eligible_at,confirmations,opened_at)
                             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?16,?16,?17,?18,
                                    CASE WHEN ?13='open' THEN ?16 ELSE NULL END)",
                            params![
                                id,
                                kind.entity_kind(),
                                subject.entity_key,
                                kind.as_str(),
                                binding.task_id,
                                binding.attempt_id,
                                binding.role,
                                binding.lane_id,
                                binding.role_generation_id,
                                binding.session_id,
                                binding.transcript_epoch,
                                binding.source_id,
                                state,
                                fingerprint,
                                evidence.to_string(),
                                self.now_text,
                                last_eligible_at,
                                confirmations
                            ],
                        )?;
                        id
                    }
                };
                if opens {
                    self.audit(
                        &id,
                        "attention.observation.opened",
                        serde_json::json!({"kind":kind.as_str(),"entity_key":subject.entity_key}),
                    )?;
                }
                Ok(())
            }
            (None, Finding::Suspended { .. } | Finding::Ended(_)) => Ok(()),
            (Some(stored), Finding::Suspended { uncertain }) => {
                match stored.state.as_str() {
                    "candidate" => {
                        self.transaction.execute(
                            "DELETE FROM attention_observations WHERE id=?1",
                            params![stored.id],
                        )?;
                    }
                    "open" if uncertain && !stored.uncertain => {
                        self.transaction.execute(
                            "UPDATE attention_observations SET uncertain=1,last_seen_at=?1 WHERE id=?2",
                            params![self.now_text, stored.id],
                        )?;
                    }
                    _ => {}
                }
                Ok(())
            }
            (Some(stored), Finding::Ended(reason)) => {
                match stored.state.as_str() {
                    "candidate" => {
                        self.transaction.execute(
                            "DELETE FROM attention_observations WHERE id=?1",
                            params![stored.id],
                        )?;
                    }
                    "open" => {
                        self.transaction.execute(
                            "UPDATE attention_observations SET state='resolved',uncertain=0,
                                    resolved_at=?1,resolution_reason=?2,last_seen_at=?1
                             WHERE id=?3",
                            params![self.now_text, reason, stored.id],
                        )?;
                        self.audit(
                            &stored.id,
                            "attention.observation.resolved",
                            serde_json::json!({"kind":kind.as_str(),"entity_key":subject.entity_key,"reason":reason}),
                        )?;
                    }
                    _ => {}
                }
                Ok(())
            }
        }
    }

    fn running_current_sessions(&self) -> Result<BTreeSet<(String, String)>> {
        let mut statement = self.transaction.prepare(&format!(
            "SELECT s.id,s.transcript_epoch FROM sessions s
             JOIN role_generations rg ON rg.id=s.role_generation_id
             JOIN attempts a ON a.id=rg.attempt_id JOIN tasks t ON t.id=a.task_id
             WHERE s.status='running' AND {OBSERVED_CURRENT_ATTEMPT_SQL}"
        ))?;
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        Ok(rows)
    }

    fn observe_unaccepted_processes(&self) -> Result<()> {
        let kind = ObservationKind::ProcessWithoutAcceptedTurn;
        let mut subjects = self.running_current_sessions()?;
        subjects.extend(
            self.unresolved(kind)?
                .into_iter()
                .filter_map(|row| Some((row.session_id?, row.transcript_epoch?))),
        );
        for (session_id, epoch) in subjects {
            let (subject, finding) = self.unaccepted_process(&session_id, &epoch)?;
            self.advance(subject, finding)?;
        }
        Ok(())
    }

    fn unaccepted_process(
        &self,
        session_id: &str,
        epoch: &str,
    ) -> Result<(ObservationSubject, Finding)> {
        type Row = (
            ObservationBinding,
            String,
            String,
            bool,
            Option<String>,
            bool,
            bool,
            Option<String>,
            Option<String>,
            bool,
            bool,
        );
        let subject = ObservationSubject::new(
            ObservationKind::ProcessWithoutAcceptedTurn,
            format!("{session_id}:{epoch}"),
        );
        let row: Option<Row> = self
            .transaction
            .query_row(
                &format!(
                    "WITH {}
                     SELECT t.id,a.id,rg.role,rg.lane_id,rg.id,
                            (SELECT ri.id FROM resume_invocations ri WHERE ri.session_id=s.id
                               AND ri.transcript_epoch=s.transcript_epoch
                             ORDER BY ri.resume_ordinal DESC LIMIT 1),
                            s.transcript_epoch,s.status,s.exit_json IS NOT NULL,s.process_identity_json,
                            {OBSERVED_CURRENT_ATTEMPT_SQL},{OBSERVED_EFFECTIVE_GENERATION_SQL},
                            (SELECT start.id FROM hook_events start
                             WHERE start.rowid=(SELECT hook_rowid FROM invocation_start)),
                            (SELECT start.received_at FROM hook_events start
                             WHERE start.rowid=(SELECT hook_rowid FROM invocation_start)),
                            EXISTS(SELECT 1 FROM accepted),{OBSERVED_PERSON_GATE_SQL}
                     FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
                     JOIN attempts a ON a.id=rg.attempt_id JOIN tasks t ON t.id=a.task_id
                     WHERE s.id=?1",
                    crate::workflow::CURRENT_TURN_HOOKS_SQL
                ),
                params![session_id, self.now_text],
                |row| {
                    Ok((
                        ObservationBinding {
                            task_id: row.get(0)?,
                            attempt_id: row.get(1)?,
                            role: row.get(2)?,
                            lane_id: row.get(3)?,
                            role_generation_id: row.get(4)?,
                            session_id: Some(session_id.to_owned()),
                            transcript_epoch: Some(epoch.to_owned()),
                            source_id: row.get(5)?,
                        },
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
            .optional()?;
        let Some((
            binding,
            current_epoch,
            status,
            exit_recorded,
            process_json,
            current_attempt,
            effective,
            start_id,
            started_at,
            accepted,
            gated,
        )) = row
        else {
            return Ok((subject, Finding::Suspended { uncertain: false }));
        };
        let finding = if !current_attempt {
            Finding::ended("attempt_retired")
        } else if !effective {
            Finding::ended("role_replaced")
        } else if current_epoch != epoch {
            Finding::ended("invocation_replaced")
        } else if accepted {
            Finding::ended("turn_accepted")
        } else if status == "exited" && exit_recorded {
            Finding::ended("process_exited")
        } else if status != "running" {
            Finding::Suspended { uncertain: false }
        } else if let (Some(start_id), Some(started_at)) = (start_id, started_at) {
            let generation = binding.role_generation_id.as_deref().unwrap_or_default();
            match self.invocation_live(session_id, generation, epoch, process_json.as_deref()) {
                None | Some(false) => Finding::Suspended { uncertain: true },
                Some(true) if gated || self.native_prompt_waiting(session_id)? => {
                    Finding::Suspended { uncertain: false }
                }
                Some(true) => Finding::Holds {
                    ready: at_least(
                        &started_at,
                        self.now,
                        crate::workflow::ACCEPTANCE_OBSERVATION_SECONDS,
                    ),
                    evidence: serde_json::json!({
                        "session_start_hook_event_id":start_id,
                        "session_started_at":started_at,
                        "threshold_seconds":crate::workflow::ACCEPTANCE_OBSERVATION_SECONDS,
                    }),
                    fingerprint: start_id,
                    unchanged_seconds: None,
                },
            }
        } else {
            // Without this invocation's trusted start, absence of acceptance means nothing.
            Finding::Suspended { uncertain: false }
        };
        Ok((subject.bound(binding), finding))
    }

    fn observe_quiet_turns(&self) -> Result<()> {
        let kind = ObservationKind::QuietTurn;
        let mut subjects = BTreeSet::new();
        for (session_id, epoch) in self.running_current_sessions()? {
            let accepted: Option<String> = self
                .transaction
                .query_row(
                    &format!(
                        "WITH {} SELECT id FROM accepted",
                        crate::workflow::CURRENT_TURN_HOOKS_SQL
                    ),
                    params![session_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(accepted) = accepted {
                subjects.insert((session_id, epoch, accepted));
            }
        }
        subjects.extend(
            self.unresolved(kind)?
                .into_iter()
                .filter_map(|row| Some((row.session_id?, row.transcript_epoch?, row.source_id?))),
        );
        for (session_id, epoch, accepted) in subjects {
            let (subject, finding) = self.quiet_turn(&session_id, &epoch, &accepted)?;
            self.advance(subject, finding)?;
        }
        Ok(())
    }

    fn quiet_turn(
        &self,
        session_id: &str,
        epoch: &str,
        accepted_hook_id: &str,
    ) -> Result<(ObservationSubject, Finding)> {
        type Row = (
            ObservationBinding,
            String,
            String,
            bool,
            Option<String>,
            bool,
            bool,
            Option<String>,
            Option<String>,
            Option<i64>,
            i64,
            String,
            bool,
            bool,
            bool,
        );
        let kind = ObservationKind::QuietTurn;
        let subject =
            ObservationSubject::new(kind, format!("{session_id}:{epoch}:{accepted_hook_id}"));
        let row: Option<Row> = self
            .transaction
            .query_row(
                &format!(
                    "WITH {}
                     SELECT t.id,a.id,rg.role,rg.lane_id,rg.id,s.transcript_epoch,s.status,
                            s.exit_json IS NOT NULL,s.process_identity_json,
                            {OBSERVED_CURRENT_ATTEMPT_SQL},{OBSERVED_EFFECTIVE_GENERATION_SQL},
                            (SELECT id FROM accepted),(SELECT received_at FROM accepted),
                            (SELECT MAX(hook_rowid) FROM current_hooks),s.transcript_last_sequence,
                            s.capture_state,
                            EXISTS(SELECT 1 FROM current_hooks later WHERE later.event_name='Stop'
                              AND later.hook_rowid>(SELECT hook_rowid FROM accepted)
                              AND {}),
                            EXISTS(SELECT 1 FROM role_results report WHERE report.session_id=s.id
                              AND report.role_generation_id=s.role_generation_id
                              AND julianday(report.created_at)>=julianday((SELECT received_at FROM accepted))
                              AND NOT EXISTS(SELECT 1 FROM role_result_supersessions retired WHERE retired.role_result_id=report.id)
                              AND NOT EXISTS(SELECT 1 FROM audit_events retired WHERE retired.event_code='role_result.superseded'
                                AND retired.entity_kind='role_result' AND retired.entity_id=report.id)),
                            {OBSERVED_PERSON_GATE_SQL}
                     FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
                     JOIN attempts a ON a.id=rg.attempt_id JOIN tasks t ON t.id=a.task_id
                     WHERE s.id=?1",
                    crate::workflow::CURRENT_TURN_HOOKS_SQL,
                    crate::workflow::belongs_to_accepted_turn("later")
                ),
                params![session_id, self.now_text],
                |row| {
                    Ok((
                        ObservationBinding {
                            task_id: row.get(0)?,
                            attempt_id: row.get(1)?,
                            role: row.get(2)?,
                            lane_id: row.get(3)?,
                            role_generation_id: row.get(4)?,
                            session_id: Some(session_id.to_owned()),
                            transcript_epoch: Some(epoch.to_owned()),
                            source_id: Some(accepted_hook_id.to_owned()),
                        },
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
                        row.get(16)?,
                        row.get(17)?,
                        row.get(18)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            binding,
            current_epoch,
            status,
            exit_recorded,
            process_json,
            current_attempt,
            effective,
            current_accepted,
            accepted_at,
            hook_watermark,
            sequence,
            capture_state,
            stopped,
            reported,
            gated,
        )) = row
        else {
            return Ok((subject, Finding::Suspended { uncertain: false }));
        };
        let fingerprint = format!("{}:{sequence}", hook_watermark.unwrap_or_default());
        let finding = if !current_attempt {
            Finding::ended("attempt_retired")
        } else if !effective {
            Finding::ended("role_replaced")
        } else if current_epoch != epoch {
            Finding::ended("invocation_replaced")
        } else if status == "exited" && exit_recorded {
            Finding::ended("process_exited")
        } else if let (Some(current_accepted), Some(accepted_at)) = (current_accepted, accepted_at)
        {
            let generation = binding.role_generation_id.as_deref().unwrap_or_default();
            if current_accepted != accepted_hook_id {
                Finding::ended("superseded_by_newer_turn")
            } else if stopped || reported {
                Finding::ended("turn_completed")
            } else if status != "running" {
                Finding::Suspended { uncertain: false }
            } else if capture_state != "capturing" {
                Finding::Suspended { uncertain: true }
            } else if self.invocation_live(session_id, generation, epoch, process_json.as_deref())
                != Some(true)
            {
                Finding::Suspended { uncertain: true }
            } else if self
                .stored(kind, &subject.entity_key)?
                .is_some_and(|stored| stored.state == "open" && stored.fingerprint != fingerprint)
            {
                Finding::ended("activity_resumed")
            } else if gated || self.native_prompt_waiting(session_id)? {
                Finding::Suspended { uncertain: false }
            } else {
                Finding::Holds {
                    ready: at_least(&accepted_at, self.now, QUIET_TURN_AGE_SECONDS),
                    evidence: serde_json::json!({
                        "accepted_hook_event_id":accepted_hook_id,
                        "accepted_at":accepted_at,
                        "turn_age_threshold_seconds":QUIET_TURN_AGE_SECONDS,
                        "quiet_threshold_seconds":QUIET_TURN_UNCHANGED_SECONDS,
                    }),
                    fingerprint,
                    unchanged_seconds: Some(QUIET_TURN_UNCHANGED_SECONDS),
                }
            }
        } else {
            Finding::Suspended { uncertain: false }
        };
        Ok((subject.bound(binding), finding))
    }

    fn observe_attempts_without_live_session(
        &self,
        bundles: &crate::provider_compatibility::BundleSet,
    ) -> Result<()> {
        let kind = ObservationKind::AttemptWithoutLiveSession;
        let waiting =
            crate::coordinator::attempts_waiting_on_manager_turn(self.transaction, bundles)?;
        let mut subjects = waiting.iter().cloned().collect::<BTreeSet<_>>();
        subjects.extend(
            self.unresolved(kind)?
                .into_iter()
                .filter_map(|row| row.attempt_id),
        );
        for attempt_id in subjects {
            let (subject, finding) =
                self.attempt_without_live_session(&attempt_id, waiting.contains(&attempt_id))?;
            self.advance(subject, finding)?;
        }
        Ok(())
    }

    pub(super) fn attempt_without_live_session(
        &self,
        attempt_id: &str,
        waiting_on_manager: bool,
    ) -> Result<(ObservationSubject, Finding)> {
        let subject = ObservationSubject::new(
            ObservationKind::AttemptWithoutLiveSession,
            attempt_id.to_owned(),
        );
        let attempt: Option<(String, String, String, bool, bool)> = self
            .transaction
            .query_row(
                &format!(
                    "SELECT t.id,a.status,a.phase,{OBSERVED_CURRENT_ATTEMPT_SQL},
                            EXISTS(SELECT 1 FROM role_generations reserved WHERE reserved.attempt_id=a.id
                              AND reserved.role='manager' AND reserved.status='launch_reserved')
                     FROM attempts a JOIN tasks t ON t.id=a.task_id WHERE a.id=?1"
                ),
                params![attempt_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .optional()?;
        let Some((task_id, status, phase, current_attempt, manager_reserved)) = attempt else {
            return Ok((subject, Finding::Suspended { uncertain: false }));
        };
        let binding = ObservationBinding {
            task_id: Some(task_id),
            attempt_id: Some(attempt_id.to_owned()),
            role: Some(RoleKind::Manager.to_string()),
            ..ObservationBinding::default()
        };
        if !current_attempt {
            return Ok((subject.bound(binding), Finding::ended("attempt_retired")));
        }
        if status != "running" {
            return Ok((
                subject.bound(binding),
                Finding::ended("attempt_not_running"),
            ));
        }
        if !waiting_on_manager {
            return Ok((
                subject.bound(binding),
                Finding::ended("session_not_required"),
            ));
        }
        if matches!(
            self.processes,
            crate::supervisor::ProcessSnapshot::Unavailable
        ) {
            return Ok((
                subject.bound(binding),
                Finding::Suspended { uncertain: true },
            ));
        }
        let sessions: Vec<(String, String, String, Option<String>, String, bool)> = {
            let mut statement = self.transaction.prepare(&format!(
                "SELECT s.id,s.role_generation_id,s.transcript_epoch,s.process_identity_json,s.status,
                        s.exit_json IS NOT NULL
                 FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
                 JOIN attempts a ON a.id=rg.attempt_id JOIN tasks t ON t.id=a.task_id
                 WHERE rg.attempt_id=?1 AND {OBSERVED_EFFECTIVE_GENERATION_SQL} ORDER BY s.id"
            ))?;
            let rows = statement
                .query_map(params![attempt_id], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let mut uncertain = false;
        for (session_id, generation_id, epoch, process_json, session_status, exit_recorded) in
            &sessions
        {
            let live =
                self.invocation_live(session_id, generation_id, epoch, process_json.as_deref());
            if live == Some(true) {
                return Ok((
                    subject.bound(binding),
                    Finding::ended("effective_session_live"),
                ));
            }
            let confirmed_ended =
                (session_status == "exited" && *exit_recorded) || session_status == "launch_failed";
            uncertain |= !confirmed_ended;
        }
        let finding = if uncertain {
            Finding::Suspended { uncertain: true }
        } else if manager_reserved {
            Finding::Suspended { uncertain: false }
        } else {
            Finding::Holds {
                fingerprint: phase.clone(),
                evidence: serde_json::json!({
                    "phase":phase,
                    "threshold_seconds":NO_LIVE_SESSION_SECONDS,
                }),
                ready: true,
                unchanged_seconds: Some(NO_LIVE_SESSION_SECONDS),
            }
        };
        Ok((subject.bound(binding), finding))
    }

    fn observe_unaccepted_guidance(&self) -> Result<()> {
        let kind = ObservationKind::GuidanceUnaccepted;
        let mut subjects: BTreeSet<(String, String, String)> = {
            let mut statement = self.transaction.prepare(&format!(
                "SELECT g.id,g.delivery_session_id,g.delivery_transcript_epoch
                 FROM guidance_messages g JOIN attempts a ON a.id=g.attempt_id
                 JOIN tasks t ON t.id=a.task_id
                 WHERE g.state='written_awaiting_submit' AND g.delivery_session_id IS NOT NULL
                   AND g.delivery_transcript_epoch IS NOT NULL AND {OBSERVED_CURRENT_ATTEMPT_SQL}"
            ))?;
            let rows = statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<rusqlite::Result<BTreeSet<_>>>()?;
            rows
        };
        subjects.extend(
            self.unresolved(kind)?
                .into_iter()
                .filter_map(|row| Some((row.source_id?, row.session_id?, row.transcript_epoch?))),
        );
        for (guidance_id, session_id, epoch) in subjects {
            let (subject, finding) = self.unaccepted_guidance(&guidance_id, &session_id, &epoch)?;
            self.advance(subject, finding)?;
        }
        Ok(())
    }

    fn unaccepted_guidance(
        &self,
        guidance_id: &str,
        session_id: &str,
        epoch: &str,
    ) -> Result<(ObservationSubject, Finding)> {
        type Row = (
            ObservationBinding,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
            bool,
            Option<String>,
        );
        let subject = ObservationSubject::new(
            ObservationKind::GuidanceUnaccepted,
            format!("{guidance_id}:{session_id}:{epoch}"),
        );
        let row: Option<Row> = self
            .transaction
            .query_row(
                &format!(
                    "SELECT t.id,a.id,rg.role,rg.lane_id,rg.id,g.state,g.written_at,
                            g.delivery_session_id,g.delivery_transcript_epoch,rg.status,
                            {OBSERVED_CURRENT_ATTEMPT_SQL},s.transcript_epoch
                     FROM guidance_messages g JOIN role_generations rg ON rg.id=g.role_generation_id
                     JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
                     LEFT JOIN sessions s ON s.id=g.delivery_session_id
                     WHERE g.id=?1"
                ),
                params![guidance_id],
                |row| {
                    Ok((
                        ObservationBinding {
                            task_id: row.get(0)?,
                            attempt_id: row.get(1)?,
                            role: row.get(2)?,
                            lane_id: row.get(3)?,
                            role_generation_id: row.get(4)?,
                            session_id: Some(session_id.to_owned()),
                            transcript_epoch: Some(epoch.to_owned()),
                            source_id: Some(guidance_id.to_owned()),
                        },
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                        row.get(9)?,
                        row.get(10)?,
                        row.get(11)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            binding,
            state,
            written_at,
            delivery_session,
            delivery_epoch,
            generation_status,
            current_attempt,
            current_epoch,
        )) = row
        else {
            return Ok((subject, Finding::Suspended { uncertain: false }));
        };
        let finding = if !current_attempt {
            Finding::ended("attempt_retired")
        } else if matches!(
            state.as_str(),
            "submitted" | "acknowledged" | "cancelled" | "abandoned"
        ) {
            Finding::Ended(format!("guidance_{state}"))
        } else if matches!(generation_status.as_str(), "replaced" | "revoked") {
            Finding::ended("invocation_retired")
        } else if current_epoch
            .as_deref()
            .is_some_and(|current| current != epoch)
        {
            Finding::ended("invocation_retired")
        } else if delivery_session
            .as_deref()
            .is_some_and(|delivery| delivery != session_id)
            || delivery_epoch
                .as_deref()
                .is_some_and(|delivery| delivery != epoch)
        {
            Finding::ended("delivery_replaced")
        } else if state != "written_awaiting_submit"
            || current_epoch.is_none()
            || delivery_session.is_none()
            || delivery_epoch.is_none()
        {
            Finding::Suspended { uncertain: true }
        } else if let Some(written_at) = written_at {
            Finding::Holds {
                ready: at_least(
                    &written_at,
                    self.now,
                    crate::workflow::ACCEPTANCE_OBSERVATION_SECONDS,
                ),
                evidence: serde_json::json!({
                    "written_at":written_at,
                    "threshold_seconds":crate::workflow::ACCEPTANCE_OBSERVATION_SECONDS,
                }),
                fingerprint: written_at,
                unchanged_seconds: None,
            }
        } else {
            Finding::Suspended { uncertain: false }
        };
        Ok((subject.bound(binding), finding))
    }

    fn observe_permissions_on_exited_sessions(&self) -> Result<()> {
        let kind = ObservationKind::PermissionOnExitedSession;
        let mut subjects: BTreeSet<String> = {
            let mut statement = self.transaction.prepare(&format!(
                "SELECT p.id FROM permission_requests p JOIN sessions s ON s.id=p.session_id
                 JOIN attempts a ON a.id=p.attempt_id JOIN tasks t ON t.id=a.task_id
                 WHERE p.state='pending' AND s.status='exited'
                   AND {OBSERVED_CURRENT_ATTEMPT_SQL}
                   AND NOT EXISTS(SELECT 1 FROM permission_native_resolutions native
                                  WHERE native.permission_request_id=p.id)"
            ))?;
            let rows = statement
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<BTreeSet<_>>>()?;
            rows
        };
        subjects.extend(
            self.unresolved(kind)?
                .into_iter()
                .filter_map(|row| row.source_id),
        );
        for request_id in subjects {
            let (subject, finding) = self.permission_on_exited_session(&request_id)?;
            self.advance(subject, finding)?;
        }
        Ok(())
    }

    fn permission_on_exited_session(
        &self,
        request_id: &str,
    ) -> Result<(ObservationSubject, Finding)> {
        type Row = (ObservationBinding, String, bool, String, bool, bool, bool);
        let subject = ObservationSubject::new(
            ObservationKind::PermissionOnExitedSession,
            request_id.to_owned(),
        );
        let row: Option<Row> = self
            .transaction
            .query_row(
                &format!(
                    "SELECT t.id,a.id,p.role,rg.lane_id,p.role_generation_id,p.session_id,
                            s.transcript_epoch,p.state,
                            EXISTS(SELECT 1 FROM permission_native_resolutions native
                                   WHERE native.permission_request_id=p.id),
                            s.status,s.exit_json IS NOT NULL,
                            s.role_generation_id=p.role_generation_id AND {OBSERVED_EFFECTIVE_GENERATION_SQL},
                            {OBSERVED_CURRENT_ATTEMPT_SQL}
                     FROM permission_requests p JOIN sessions s ON s.id=p.session_id
                     JOIN role_generations rg ON rg.id=p.role_generation_id
                     JOIN attempts a ON a.id=p.attempt_id JOIN tasks t ON t.id=a.task_id
                     WHERE p.id=?1"
                ),
                params![request_id],
                |row| {
                    Ok((
                        ObservationBinding {
                            task_id: row.get(0)?,
                            attempt_id: row.get(1)?,
                            role: row.get(2)?,
                            lane_id: row.get(3)?,
                            role_generation_id: row.get(4)?,
                            session_id: row.get(5)?,
                            transcript_epoch: row.get(6)?,
                            source_id: Some(request_id.to_owned()),
                        },
                        row.get(7)?,
                        row.get(8)?,
                        row.get(9)?,
                        row.get(10)?,
                        row.get(11)?,
                        row.get(12)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            binding,
            state,
            natively_resolved,
            session_status,
            exit_recorded,
            same_binding,
            current_attempt,
        )) = row
        else {
            return Ok((subject, Finding::Suspended { uncertain: false }));
        };
        let prior_epoch: Option<String> = self.transaction.query_row(
            "SELECT transcript_epoch FROM attention_observations WHERE kind='permission_on_exited_session'
               AND entity_key=?1 AND state IN ('candidate','open')", params![request_id], |row| row.get(0),
        ).optional()?.flatten();
        let finding = if !current_attempt {
            Finding::ended("attempt_retired")
        } else if state != "pending" || natively_resolved {
            Finding::ended("request_settled")
        } else if !same_binding
            || prior_epoch
                .as_deref()
                .is_some_and(|prior| binding.transcript_epoch.as_deref() != Some(prior))
        {
            Finding::ended("binding_superseded")
        } else if session_status != "exited" || !exit_recorded {
            Finding::Suspended { uncertain: false }
        } else {
            Finding::Holds {
                fingerprint: request_id.to_owned(),
                evidence: serde_json::json!({"session_status":session_status}),
                ready: true,
                unchanged_seconds: None,
            }
        };
        Ok((subject.bound(binding), finding))
    }

    fn observe_resume_failures_after_acceptance(&self) -> Result<()> {
        let kind = ObservationKind::ResumeFailureAfterAcceptance;
        let mut subjects: BTreeSet<String> = {
            let mut statement = self.transaction.prepare(&format!(
                "SELECT rejection.id FROM tasks t JOIN attempts a ON a.task_id=t.id
                 JOIN role_generations rg ON rg.attempt_id=a.id
                 JOIN sessions s ON s.role_generation_id=rg.id
                 JOIN audit_events rejection ON rejection.entity_kind='session'
                   AND rejection.entity_id=s.id AND rejection.event_code='session.resume.rejected'
                   AND json_extract(rejection.detail_json,'$.attempt_id')=a.id
                 WHERE t.attention='resume_failed' AND {OBSERVED_CURRENT_ATTEMPT_SQL}"
            ))?;
            let rows = statement
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<BTreeSet<_>>>()?;
            rows
        };
        subjects.extend(
            self.unresolved(kind)?
                .into_iter()
                .filter_map(|row| row.source_id),
        );
        for rejection_id in subjects {
            let (subject, finding) = self.resume_failure_after_acceptance(&rejection_id)?;
            self.advance(subject, finding)?;
        }
        Ok(())
    }

    /// The causal conditions of `reconcile_accepted_resume_turn`, read without its mutations.
    fn resume_failure_after_acceptance(
        &self,
        rejection_id: &str,
    ) -> Result<(ObservationSubject, Finding)> {
        type Row = (
            ObservationBinding,
            String,
            String,
            bool,
            Option<String>,
            bool,
            bool,
            bool,
        );
        let subject = ObservationSubject::new(
            ObservationKind::ResumeFailureAfterAcceptance,
            rejection_id.to_owned(),
        );
        let row: Option<Row> = self
            .transaction
            .query_row(
                &format!(
                    "SELECT t.id,a.id,json_extract(e.detail_json,'$.role'),
                            json_extract(e.detail_json,'$.lane_id'),
                            json_extract(e.detail_json,'$.role_generation_id'),e.entity_id,
                            s.transcript_epoch,
                            t.attention,a.status,{OBSERVED_CURRENT_ATTEMPT_SQL},
                            (SELECT reconciled.id FROM audit_events reconciled,
                                    json_each(reconciled.detail_json,'$.rejection_event_ids') listed
                             JOIN resume_invocations ri ON ri.id=json_extract(reconciled.detail_json,'$.resume_invocation_id')
                             JOIN hook_events accepted ON accepted.id=json_extract(reconciled.detail_json,'$.superseding_hook_event_id')
                             WHERE reconciled.event_code='session.resume.turn_reconciled'
                               AND reconciled.entity_kind='session' AND reconciled.entity_id=s.id
                               AND json_extract(reconciled.detail_json,'$.role_generation_id')=rg.id
                               AND json_extract(reconciled.detail_json,'$.transcript_epoch')=s.transcript_epoch
                               AND ri.session_id=s.id AND ri.transcript_epoch=s.transcript_epoch
                               AND ri.prior_transcript_epoch=json_extract(e.detail_json,'$.transcript_epoch')
                               AND ri.resume_ordinal-1=CAST(json_extract(e.detail_json,'$.resume_count') AS INTEGER)
                               AND julianday(e.created_at)<=julianday(ri.created_at)
                               AND accepted.session_id=s.id AND accepted.role_generation_id=rg.id
                               AND accepted.event_name='UserPromptSubmit'
                               AND listed.value=e.id ORDER BY reconciled.rowid DESC LIMIT 1),
                            (EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=a.id
                               AND c.kind!='transition_proposal'
                               AND c.state NOT IN ('finished','cancelled','superseded','rejected','failed','abandoned'))
                             OR EXISTS(SELECT 1 FROM restart_candidates rc WHERE rc.attempt_id=a.id
                               AND rc.state NOT IN ('resumed','released_fresh_dispatch','cancelled'))
                             OR EXISTS(SELECT 1 FROM recovery_records r WHERE r.attempt_id=a.id
                               AND r.state='attention_required')
                             OR EXISTS(SELECT 1 FROM rework_intents rw WHERE rw.new_attempt_id=a.id
                               AND rw.state NOT IN ('completed','cancelled','failed'))
                             OR EXISTS(SELECT 1 FROM switch_intents si WHERE si.attempt_id=a.id
                               AND si.state NOT IN {SWITCH_NON_HOLD_STATES_SQL})),
                            EXISTS(SELECT 1 FROM audit_events other JOIN sessions other_session ON other_session.id=other.entity_id
                              WHERE other.event_code='session.resume.rejected' AND other.entity_kind='session'
                                AND json_extract(other.detail_json,'$.attempt_id')=a.id AND other.id!=e.id
                                AND other_session.transcript_epoch=json_extract(other.detail_json,'$.transcript_epoch')
                                AND other_session.resume_count=CAST(json_extract(other.detail_json,'$.resume_count') AS INTEGER)
                                AND NOT EXISTS(SELECT 1 FROM audit_events route
                                  WHERE route.event_code='session.resume.fresh_route.reserved'
                                    AND json_extract(route.detail_json,'$.rejection_event_id')=other.id)
                                AND NOT EXISTS(SELECT 1 FROM audit_events reconciled,
                                    json_each(reconciled.detail_json,'$.rejection_event_ids') listed
                                  WHERE reconciled.event_code='session.resume.turn_reconciled'
                                    AND listed.value=other.id)),({OBSERVED_EFFECTIVE_GENERATION_SQL}
                                      AND s.role_generation_id=json_extract(e.detail_json,'$.role_generation_id'))
                     FROM audit_events e
                     JOIN attempts a ON a.id=json_extract(e.detail_json,'$.attempt_id')
                     JOIN tasks t ON t.id=a.task_id
                     JOIN sessions s ON s.id=e.entity_id
                     JOIN role_generations rg ON rg.id=s.role_generation_id
                     WHERE e.id=?1 AND e.event_code='session.resume.rejected'"
                ),
                params![rejection_id],
                |row| {
                    Ok((
                        ObservationBinding {
                            task_id: row.get(0)?,
                            attempt_id: row.get(1)?,
                            role: row.get(2)?,
                            lane_id: row.get(3)?,
                            role_generation_id: row.get(4)?,
                            session_id: row.get(5)?,
                            transcript_epoch: row.get(6)?,
                            source_id: Some(rejection_id.to_owned()),
                        },
                        row.get(7)?,
                        row.get(8)?,
                        row.get(9)?,
                        row.get(10)?,
                        row.get(11)?,
                        row.get(12)?,
                        row.get(13)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            binding,
            attention,
            attempt_status,
            current_attempt,
            reconciled,
            independent_hold,
            other_rejection,
            effective,
        )) = row
        else {
            return Ok((subject, Finding::Suspended { uncertain: false }));
        };
        let prior_epoch: Option<String> = self.transaction.query_row(
            "SELECT transcript_epoch FROM attention_observations WHERE kind='resume_failure_after_acceptance'
               AND entity_key=?1 AND state IN ('candidate','open')", params![rejection_id], |row| row.get(0),
        ).optional()?.flatten();
        let provider_hold = match binding.session_id.as_deref() {
            Some(session_id) => {
                provider_failure_hold_for_session(self.transaction, session_id)?.is_some()
            }
            None => false,
        };
        let finding = if !current_attempt {
            Finding::ended("attempt_retired")
        } else if !effective {
            Finding::ended("role_replaced")
        } else if prior_epoch
            .as_deref()
            .is_some_and(|prior| binding.transcript_epoch.as_deref() != Some(prior))
        {
            Finding::ended("invocation_replaced")
        } else if attention != "resume_failed" {
            Finding::ended("hold_reconciled")
        } else if independent_hold {
            Finding::ended("independent_hold")
        } else if provider_hold {
            if self
                .stored(subject.kind, &subject.entity_key)?
                .is_some_and(|stored| stored.state == "open")
            {
                Finding::ended("provider_failure_hold")
            } else {
                Finding::Suspended { uncertain: false }
            }
        } else if other_rejection {
            Finding::ended("other_rejection_binds")
        } else if attempt_status != "needs_input" {
            Finding::ended("attempt_not_waiting_on_resume")
        } else if let Some(reconciled) = reconciled {
            let accepted_current: bool = self.transaction.query_row(
                &format!("WITH {} SELECT EXISTS(SELECT 1 FROM current_hooks current
                    JOIN audit_events reconciled ON reconciled.id=?2
                    WHERE current.id=json_extract(reconciled.detail_json,'$.superseding_hook_event_id')
                      AND current.event_name='UserPromptSubmit')", crate::workflow::CURRENT_TURN_HOOKS_SQL),
                params![binding.session_id, reconciled], |row| row.get(0),
            )?;
            if accepted_current {
                Finding::Holds {
                    evidence: serde_json::json!({"turn_reconciled_event_id":reconciled}),
                    fingerprint: reconciled,
                    ready: true,
                    unchanged_seconds: None,
                }
            } else {
                Finding::Suspended { uncertain: false }
            }
        } else {
            Finding::Suspended { uncertain: false }
        };
        Ok((subject.bound(binding), finding))
    }

    fn observe_busy_after_exit(&self) -> Result<()> {
        let kind = ObservationKind::BusyAfterExit;
        let mut subjects: BTreeSet<(String, String)> = {
            let mut statement = self.transaction.prepare(&format!(
                "SELECT s.id,s.transcript_epoch FROM sessions s
                 JOIN role_generations rg ON rg.id=s.role_generation_id
                 JOIN attempts a ON a.id=rg.attempt_id JOIN tasks t ON t.id=a.task_id
                 WHERE s.status='exited' AND s.readiness_state IN ('busy','busy_unresolved_hook_work')
                   AND json_type(s.exit_json,'$.app_stop_requested') IN ('true','false')
                   AND {OBSERVED_CURRENT_ATTEMPT_SQL}"
            ))?;
            let rows = statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<BTreeSet<_>>>()?;
            rows
        };
        subjects.extend(
            self.unresolved(kind)?
                .into_iter()
                .filter_map(|row| Some((row.session_id?, row.transcript_epoch?))),
        );
        for (session_id, epoch) in subjects {
            let (subject, finding) = self.busy_after_exit(&session_id, &epoch)?;
            self.advance(subject, finding)?;
        }
        Ok(())
    }

    fn busy_after_exit(
        &self,
        session_id: &str,
        epoch: &str,
    ) -> Result<(ObservationSubject, Finding)> {
        type Row = (
            ObservationBinding,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            bool,
            bool,
            Option<String>,
            bool,
            bool,
            bool,
        );
        let subject = ObservationSubject::new(
            ObservationKind::BusyAfterExit,
            format!("{session_id}:{epoch}"),
        );
        let row: Option<Row> = self
            .transaction
            .query_row(
                &format!(
                    "WITH {}
                     SELECT t.id,a.id,rg.role,rg.lane_id,rg.id,s.transcript_epoch,s.status,
                            s.readiness_state,json_type(s.exit_json,'$.app_stop_requested'),
                            json_extract(s.exit_json,'$.observed_at'),
                            {OBSERVED_CURRENT_ATTEMPT_SQL},{OBSERVED_EFFECTIVE_GENERATION_SQL},
                            (SELECT id FROM accepted),
                            EXISTS(SELECT 1 FROM role_results report WHERE report.session_id=s.id
                              AND report.role_generation_id=s.role_generation_id
                              AND julianday(report.created_at)>=julianday((SELECT received_at FROM accepted))
                              AND NOT EXISTS(SELECT 1 FROM role_result_supersessions retired WHERE retired.role_result_id=report.id)
                              AND NOT EXISTS(SELECT 1 FROM audit_events retired WHERE retired.event_code='role_result.superseded'
                                AND retired.entity_kind='role_result' AND retired.entity_id=report.id)),
                            EXISTS(SELECT 1 FROM audit_events stop
                              WHERE stop.event_code='manager.service_stop.claimed'
                                AND stop.entity_kind='session' AND stop.entity_id=s.id
                                AND json_extract(stop.detail_json,'$.role_generation_id')=s.role_generation_id
                                AND json_extract(stop.detail_json,'$.transcript_epoch')=s.transcript_epoch),
                            EXISTS(SELECT 1 FROM recovery_records recovery WHERE recovery.session_id=s.id
                              AND json_extract(recovery.detail_json,'$.kind')='graceful_stop_deadline'
                              AND json_extract(recovery.detail_json,'$.role_generation_id')=rg.id
                              AND json_extract(recovery.detail_json,'$.transcript_epoch')=s.transcript_epoch
                              AND recovery.process_identity_json=s.process_identity_json)
                              OR EXISTS(SELECT 1 FROM restart_candidates restart WHERE restart.session_id=s.id
                                AND restart.attempt_id=a.id
                                AND json_extract(restart.result_json,'$.restart.admission.role_generation_id')=rg.id
                                AND json_extract(restart.result_json,'$.restart.admission.prior_transcript_epoch')=s.transcript_epoch)
                     FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
                     JOIN attempts a ON a.id=rg.attempt_id JOIN tasks t ON t.id=a.task_id
                     WHERE s.id=?1",
                    crate::workflow::CURRENT_TURN_HOOKS_SQL
                ),
                params![session_id],
                |row| {
                    Ok((
                        ObservationBinding {
                            task_id: row.get(0)?,
                            attempt_id: row.get(1)?,
                            role: row.get(2)?,
                            lane_id: row.get(3)?,
                            role_generation_id: row.get(4)?,
                            session_id: Some(session_id.to_owned()),
                            transcript_epoch: Some(epoch.to_owned()),
                            source_id: None,
                        },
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
            .optional()?;
        let Some((
            binding,
            current_epoch,
            status,
            readiness,
            stop_flag,
            exited_at,
            current_attempt,
            effective,
            accepted,
            reported,
            service_stop_claimed,
            recovery_bound,
        )) = row
        else {
            return Ok((subject, Finding::Suspended { uncertain: false }));
        };
        let finding = if !current_attempt {
            Finding::ended("attempt_retired")
        } else if !effective {
            Finding::ended("role_replaced")
        } else if current_epoch != epoch {
            Finding::ended("invocation_replaced")
        } else if status != "exited" {
            Finding::Suspended { uncertain: false }
        } else if !matches!(readiness.as_str(), "busy" | "busy_unresolved_hook_work") {
            Finding::ended("readiness_corrected")
        } else if recovery_bound {
            Finding::ended("recovery_explains_exit")
        } else if reported {
            Finding::ended("report_recorded")
        } else if stop_flag.as_deref() == Some("true") || service_stop_claimed {
            Finding::ended("app_stop_requested")
        } else if stop_flag.as_deref() != Some("false") || accepted.is_none() {
            // Historical exits lost stop intent and cannot establish this disagreement.
            Finding::Suspended { uncertain: false }
        } else {
            Finding::Holds {
                fingerprint: epoch.to_owned(),
                evidence: serde_json::json!({"readiness":readiness,"exited_at":exited_at}),
                ready: true,
                unchanged_seconds: None,
            }
        };
        Ok((subject.bound(binding), finding))
    }

    fn reconcile_blocking_episodes(&self) -> Result<()> {
        let attempts: Vec<String> = {
            let mut statement = self.transaction.prepare(&format!(
                "SELECT a.id FROM attempts a JOIN tasks t ON t.id=a.task_id
                 WHERE {OBSERVED_CURRENT_ATTEMPT_SQL}
                   OR EXISTS(SELECT 1 FROM attention_observations observation
                     WHERE observation.attempt_id=a.id AND observation.kind='recurring_block'
                       AND observation.state='open') ORDER BY a.id"
            ))?;
            let rows = statement
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for attempt_id in attempts {
            reconcile_audited_blocking_episodes(
                self.transaction,
                &attempt_id,
                None,
                None,
                &self.now_text,
            )?;
        }
        Ok(())
    }

    fn observe_recurring_blocks(&self) -> Result<()> {
        type Row = (
            String,
            String,
            String,
            String,
            String,
            String,
            i64,
            Option<i64>,
            Option<i64>,
        );
        let rows: Vec<Row> = {
            let mut statement = self.transaction.prepare(&format!(
                "SELECT observation.id,observation.state,observation.attempt_id,observation.role,
                        observation.lane_id,observation.entity_key,observation.recurrence_count,
                        observation.last_counted_result_rowid,observation.reset_watermark_rowid
                 FROM attention_observations observation
                 LEFT JOIN attempts a ON a.id=observation.attempt_id LEFT JOIN tasks t ON t.id=a.task_id
                 WHERE observation.kind='recurring_block'
                   AND (observation.state='open' OR
                        (observation.recurrence_count>0 AND {OBSERVED_CURRENT_ATTEMPT_SQL}))
                   AND observation.attempt_id IS NOT NULL AND observation.role IS NOT NULL
                   AND observation.lane_id IS NOT NULL ORDER BY observation.id"
            ))?;
            let rows = statement
                .query_map([], |row| {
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
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for (id, state, attempt_id, role, lane_id, entity_key, count, counted_rowid, reset_rowid) in
            rows
        {
            let outcome = entity_key.rsplit(':').next().unwrap_or_default().to_owned();
            let mut count = count;
            let mut reset = false;
            if count > 0 {
                let after = counted_rowid.max(reset_rowid).unwrap_or_default();
                if let Some(progress) =
                    published_progress(self.transaction, &attempt_id, &role, &lane_id, after, None)?
                {
                    record_progress_reset(self.transaction, &id, &progress, &self.now_text)?;
                    count = 0;
                    reset = true;
                }
            }
            let current_attempt: Option<bool> = self
                .transaction
                .query_row(
                    &format!(
                        "SELECT {OBSERVED_CURRENT_ATTEMPT_SQL} FROM attempts a
                         JOIN tasks t ON t.id=a.task_id WHERE a.id=?1"
                    ),
                    params![attempt_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(current_attempt) = current_attempt else {
                continue;
            };
            let retired = !current_attempt;
            let binding = if retired {
                Some(false)
            } else {
                current_block(self.transaction, &attempt_id, &role, &lane_id, &outcome)?
            };
            if count == RECURRENCE_CAP && binding.is_none() {
                continue;
            }
            let visible = !retired && count == RECURRENCE_CAP && binding == Some(true);
            match (state.as_str(), visible) {
                ("open", false) => {
                    let reason = if retired {
                        "attempt_retired"
                    } else if reset {
                        "progress_published"
                    } else {
                        "block_ended"
                    };
                    self.transaction.execute(
                        "UPDATE attention_observations SET state='resolved',resolved_at=?1,
                                resolution_reason=?2,last_seen_at=?1
                         WHERE id=?3",
                        params![self.now_text, reason, id],
                    )?;
                    self.audit(
                        &id,
                        "attention.observation.resolved",
                        serde_json::json!({"kind":"recurring_block","entity_key":entity_key,"reason":reason}),
                    )?;
                }
                ("candidate" | "resolved", true) => {
                    self.transaction.execute(
                        "UPDATE attention_observations SET state='open',opened_at=?1,resolved_at=NULL,
                                resolution_reason=NULL,last_seen_at=?1
                         WHERE id=?2",
                        params![self.now_text, id],
                    )?;
                    self.audit(
                        &id,
                        "attention.observation.opened",
                        serde_json::json!({"kind":"recurring_block","entity_key":entity_key}),
                    )?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}
