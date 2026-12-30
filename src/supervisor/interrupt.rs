use super::{
    deliver_setup_retained_first_turn_signal, start_marker_for, system_boot_identity,
    GroupSignalFailed, InterruptOutcome, ProcessInfo, SessionEntry, SessionHandle, StopGeneration,
    StopTarget, Supervisor,
};
use crate::diagnostics::baseline::{Outcome, Stage};
use crate::domain::{same_process_start, ProcessGenerationAnchor, ProcessIdentity};
use crate::store::Store;
use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use std::time::Instant;

impl Supervisor {
    pub fn interrupt(&self, session_id: &str) -> Result<()> {
        self.interrupt_once(session_id).map(|_| ())
    }

    pub(crate) fn interrupt_resolved_implementer(
        &self,
        receipt: &crate::store::StoppedTurnReceipt,
    ) -> Result<bool> {
        self.interrupt_completed_turn(receipt, |store| {
            store.reserve_resolved_implementer_stop(receipt)
        })
    }

    pub(crate) fn interrupt_completed_probe_report(
        &self,
        receipt: &crate::store::StoppedTurnReceipt,
    ) -> Result<bool> {
        self.interrupt_completed_turn(receipt, |store| {
            store.reserve_completed_probe_report_stop(receipt)
        })
    }

    /// Stops the Single agent writer turn that made the receipt's report, and
    /// nothing newer: the live handle must still be that generation, epoch and
    /// process, and the store must still find the report current.
    pub(crate) fn interrupt_single_agent_report(
        &self,
        receipt: &crate::store::SingleAgentStopReceipt,
    ) -> Result<bool> {
        self.interrupt_exact_turn(
            &receipt.session_id,
            &receipt.generation_id,
            &receipt.transcript_epoch,
            Some(&receipt.process),
            |store| store.reserve_single_agent_stop(receipt),
        )
    }

    fn interrupt_completed_turn(
        &self,
        receipt: &crate::store::StoppedTurnReceipt,
        reserve: impl FnOnce(&Store) -> Result<bool>,
    ) -> Result<bool> {
        self.interrupt_exact_turn(
            &receipt.session_id,
            &receipt.generation_id,
            &receipt.transcript_epoch,
            None,
            reserve,
        )
    }

    fn interrupt_exact_turn(
        &self,
        session_id: &str,
        generation_id: &str,
        transcript_epoch: &str,
        process: Option<&ProcessIdentity>,
        reserve: impl FnOnce(&Store) -> Result<bool>,
    ) -> Result<bool> {
        let handle = self.handle(session_id)?;
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        let mut first_stop = handle
            .first_stop_requested_at
            .lock()
            .map_err(|_| anyhow!("session stop-state lock poisoned"))?;
        if first_stop.is_some()
            || !handle.owner.is_role_generation(generation_id)
            || handle.transcript_epoch != transcript_epoch
            || process.is_some_and(|process| *process != handle.process)
        {
            return Ok(false);
        }
        let target = self.attached_stop_target(&handle)?;
        if !reserve(&self.store)? {
            return Ok(false);
        }
        *first_stop = Some(Instant::now());
        self.signal_reserved(&handle, target)?;

        Ok(true)
    }

    pub fn interrupt_once(&self, session_id: &str) -> Result<InterruptOutcome> {
        let handle = self.handle(session_id)?;
        self.interrupt_handle_once(&handle)
    }

    pub(crate) fn interrupt_for_end(
        &self,
        session_id: &str,
        generation: &str,
        epoch: &str,
        process: &str,
        anchor: &ProcessGenerationAnchor,
    ) -> Result<()> {
        let handle = self.handle(session_id)?;
        if !handle.owner.is_role_generation(generation)
            || handle.transcript_epoch != epoch
            || serde_json::to_string(&handle.process)? != process
            || handle.group_leader.pid != anchor.pid
            || handle.group_leader.process_group_id != anchor.process_group_id
            || handle.group_leader.boot_identity != anchor.boot_identity
            || !same_process_start(
                &handle.group_leader.native_start_marker,
                &anchor.native_start_marker,
            )
        {
            bail!("The attached process no longer matches the task invocation")
        }
        self.process_group_members(session_id)?;
        self.interrupt_handle_once(&handle)?;
        Ok(())
    }

    pub(super) fn interrupt_handle_once(&self, handle: &SessionHandle) -> Result<InterruptOutcome> {
        let interrupt = Stage::SessionInterrupt.start();
        let result = self.reserve_and_signal_interrupt(handle);
        interrupt.finish(match &result {
            Ok(InterruptOutcome::Requested) => Outcome::Ok,
            Ok(InterruptOutcome::AlreadyRequested) => Outcome::Repeated,
            Err(error) if error.is::<GroupSignalFailed>() => Outcome::SignalFailed,
            Ok(InterruptOutcome::Stale) | Err(_) => Outcome::Refused,
        });
        result
    }

    fn reserve_and_signal_interrupt(&self, handle: &SessionHandle) -> Result<InterruptOutcome> {
        let mut first_stop = handle
            .first_stop_requested_at
            .lock()
            .map_err(|_| anyhow!("session stop-state lock poisoned"))?;
        if first_stop.is_some() {
            return Ok(InterruptOutcome::AlreadyRequested);
        }
        let mut target = self.attached_stop_target(handle)?;
        if target.requested_at.is_some() {
            return Ok(InterruptOutcome::AlreadyRequested);
        }
        self.reserve_interrupt(&mut target)?;
        *first_stop = Some(Instant::now());
        self.signal_reserved(handle, target)?;
        Ok(InterruptOutcome::Requested)
    }

    pub(super) fn reserve_interrupt(&self, target: &mut StopTarget) -> Result<()> {
        let mut db = self.store.lock()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        target.recheck(&tx)?;
        let now = Utc::now().to_rfc3339();
        Store::mark_interrupt_requested_in(&tx, &target.session, &now)?;
        tx.commit()?;
        target.requested_at.get_or_insert(now);
        Ok(())
    }

    fn attached_stop_target(&self, handle: &SessionHandle) -> Result<StopTarget> {
        let target = StopTarget::read(&*self.store.lock()?, &handle.session_id)?;
        if !target.matches(handle) {
            bail!("The attached agent changed. Refresh Watch.")
        }
        self.verify_process(handle)?;
        Ok(target)
    }

    fn signal_reserved(&self, handle: &SessionHandle, mut target: StopTarget) -> Result<()> {
        if target.requested_at.is_none() {
            target.requested_at = self.store.lock()?.query_row(
                "SELECT interrupt_requested_at FROM sessions WHERE id=?1 AND status='interrupt_requested'",
                [&target.session], |r| r.get(0),
            )?;
        }
        if target.requested_at.is_none() {
            bail!("The Stop reservation is missing.")
        }
        self.signal_target(&target, Some(handle), libc::SIGINT, None)
    }

    pub(crate) fn stop_failed_session(
        &self,
        command: &crate::domain::HumanCommand,
    ) -> Result<crate::domain::OperationResult> {
        let crate::domain::HumanCommand::StopFailedSession { binding, .. } = command else {
            bail!("expected a failed-session stop command")
        };
        let request_hash = crate::store::json_hash(command)?;
        if let Some(receipt) = self.store.operation_receipt(
            command.operation_id(),
            "human_control",
            "human_command",
            &request_hash,
        )? {
            return Ok(serde_json::from_value(receipt)?);
        }
        let handle = match self.handle(&binding.session_id) {
            Ok(handle) => handle,
            Err(error) => {
                if let Some(receipt) = self.store.operation_receipt(
                    command.operation_id(),
                    "human_control",
                    "human_command",
                    &request_hash,
                )? {
                    return Ok(serde_json::from_value(receipt)?);
                }
                return Err(error);
            }
        };
        let mut first_stop = handle
            .first_stop_requested_at
            .lock()
            .map_err(|_| anyhow!("session stop-state lock poisoned"))?;
        if let Some(receipt) = self.store.operation_receipt(
            command.operation_id(),
            "human_control",
            "human_command",
            &request_hash,
        )? {
            return Ok(serde_json::from_value(receipt)?);
        }
        if !handle.owner.is_role_generation(&binding.role_generation_id)
            || handle.transcript_epoch != binding.transcript_epoch
            || handle.process != binding.process_identity
        {
            bail!("The managed session changed. Refresh before choosing how to continue.")
        }
        let mut target = self.attached_stop_target(&handle)?;
        let (mut result, reserved) = self.store.reserve_failed_session_stop(command)?;
        if !reserved {
            return Ok(result);
        }
        let mut reserved_result = result.clone();
        if first_stop.is_some() {
            result.state = "stop_already_requested".into();
            result.detail["message"] = serde_json::json!("A stop was already requested. Checking its exit; task advancement stays paused until Continue or Run next.");
        } else {
            // A durable reservation is never replayed into another signal, even if delivery is uncertain.
            *first_stop = Some(std::time::Instant::now());
            target.version = result.version;
            target.reservation =
                Some(serde_json::json!([command.operation_id(), request_hash]).to_string());
            let delivered = self.signal_reserved(&handle, target);

            match delivered {
                Ok(()) => {
                    result.state = "stop_requested".into();
                    result.detail["message"] = serde_json::json!("Stop requested for this session. Checking its exit; other active agents may finish. Task advancement stays paused until Continue or Run next.");
                }
                Err(error) => {
                    result.detail["technical_details"] = serde_json::json!(format!("{error:#}")
                        .chars()
                        .take(2048)
                        .collect::<String>());
                }
            }
        }
        if let Err(error) = self.store.finish_failed_session_stop(&result) {
            reserved_result.detail["technical_details"] =
                serde_json::json!(format!("Could not record the stop outcome: {error:#}")
                    .chars()
                    .take(2048)
                    .collect::<String>());
            return Ok(reserved_result);
        }
        Ok(result)
    }

    pub(crate) fn deliver_recovery_stop(&self, target: &StopTarget, force: bool) -> Result<()> {
        target.require_recovery(&*self.store.lock()?)?;
        let handle = self.attached_handle(&target.session)?;
        let signal = if force { libc::SIGKILL } else { libc::SIGINT };
        self.signal_target(target, handle.as_deref(), signal, None)
    }

    pub(crate) fn signal_schedule_stop(
        &self,
        scheduled: &crate::domain::ScheduleNativeStopTarget,
        force: bool,
    ) -> Result<bool> {
        let binding = &scheduled.binding;
        if binding.process.is_none() {
            let mut connection = self.store.lock()?;
            let tx =
                connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if !crate::recipes::schedule_stop_is_current_in(&tx, binding)?
                || !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM recipe_schedule_stop_targets WHERE id=?1
                 AND occurrence_id=?2 AND session_id=?3 AND transcript_epoch=?4
                 AND status!='quiescent' AND restore_invalidated_at IS NULL)",
                    rusqlite::params![
                        scheduled.id,
                        binding.occurrence_id,
                        binding.session_id,
                        binding.transcript_epoch
                    ],
                    |row| row.get::<_, bool>(0),
                )?
            {
                bail!("Scheduled stop target changed before cancellation")
            }
            let cancelled = tx.execute(
                "UPDATE sessions SET status='launch_failed',launch_state='failed',launch_error='Scheduled stop before spawning',updated_at=?1
                 WHERE id=?2 AND transcript_epoch=?3 AND launch_state='reserved' AND status='launch_reserved'",
                rusqlite::params![Utc::now().to_rfc3339(),binding.session_id,binding.transcript_epoch],
            )?;
            if cancelled != 1 {
                bail!("Scheduled startup identity is unknown; retain recovery fence")
            }
            tx.execute("UPDATE resume_invocations SET state='proven_nondelivery',updated_at=?1 WHERE session_id=?2 AND transcript_epoch=?3 AND state='reserved'",
                rusqlite::params![Utc::now().to_rfc3339(),binding.session_id,binding.transcript_epoch])?;
            tx.execute(
                "UPDATE role_generations SET status='launch_failed' WHERE id=?1",
                [&binding.role_generation_id],
            )?;
            tx.commit()?;
            return Ok(true);
        }
        let handle = self.attached_handle(&binding.session_id)?;
        let _boundary = handle
            .as_ref()
            .map(|handle| {
                handle
                    .io_boundary
                    .lock()
                    .map_err(|_| anyhow!("session I/O boundary poisoned"))
            })
            .transpose()?;
        let mut first_stop = handle
            .as_ref()
            .map(|handle| {
                handle
                    .first_stop_requested_at
                    .lock()
                    .map_err(|_| anyhow!("session stop state poisoned"))
            })
            .transpose()?;
        let mut db = self.store.lock()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut target = StopTarget::read(&tx, &binding.session_id)?;
        if !crate::recipes::schedule_stop_is_current_in(&tx, binding)?
            || !binding.matches_process(&target.owner, &target.epoch, &target.process)
            || handle
                .as_ref()
                .is_some_and(|handle| !target.matches(handle))
        {
            bail!("Scheduled stop target changed.")
        }
        let reservation = uuid::Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        // A scheduler pass can recur after a lost reply. Graceful and forced
        // delivery each spend their own authorization once for this target.
        let reserved = tx.execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             SELECT ?1,?1,'service','session.schedule_stop.reserved','session',t.session_id,
               json_object('target',t.id,'force',?2,'requested_at',f.stop_requested_at),?3
             FROM recipe_schedule_stop_targets t JOIN recipe_schedule_fires f ON f.id=t.occurrence_id
             WHERE t.id=?4 AND t.occurrence_id=?5 AND t.session_id=?6 AND t.transcript_epoch=?7
               AND t.status!='quiescent' AND t.restore_invalidated_at IS NULL
               AND NOT EXISTS(SELECT 1 FROM audit_events e WHERE e.entity_kind='session'
                 AND e.entity_id=t.session_id AND e.event_code='session.schedule_stop.reserved'
                 AND json_extract(e.detail_json,'$.target')=t.id AND json_extract(e.detail_json,'$.force')=?2)",
            rusqlite::params![reservation, force, now, scheduled.id, binding.occurrence_id,
                binding.session_id, binding.transcript_epoch],
        )?;
        if reserved != 1 {
            return Ok(false);
        }
        if !force {
            if target.requested_at.is_some()
                || first_stop.as_ref().is_some_and(|stop| stop.is_some())
            {
                return Ok(false);
            }
            if tx.execute(
                "UPDATE sessions SET interrupt_requested_at=?1 WHERE id=?2
                 AND transcript_epoch=?3 AND interrupt_requested_at IS NULL",
                rusqlite::params![now, binding.session_id, binding.transcript_epoch],
            )? != 1
            {
                bail!("Scheduled Stop was already reserved.")
            }
            target.requested_at = Some(now);
        }
        tx.commit()?;
        drop(db);
        if !force {
            if let Some(stop) = first_stop.as_mut() {
                **stop = Some(Instant::now());
            }
        }
        let signal = if force { libc::SIGKILL } else { libc::SIGINT };
        self.signal_target(
            &target,
            handle.as_deref(),
            signal,
            Some((scheduled, &reservation)),
        )?;
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn force_stop_exact_managed_process(&self, session_id: &str) -> Result<()> {
        let handle = self.handle(session_id)?;
        let target = self.attached_stop_target(&handle)?;
        self.signal_target(&target, Some(&handle), libc::SIGKILL, None)
    }

    pub(crate) fn end_stop_target(
        db: &rusqlite::Connection,
        session: &str,
        generation: &str,
        epoch: &str,
        expected: &serde_json::Value,
    ) -> Result<(ProcessIdentity, ProcessGenerationAnchor)> {
        let (raw, anchor): (String, String) = db.query_row(
            "SELECT s.process_identity_json,s.recovery_anchor_json FROM sessions s
             JOIN role_generations g ON g.id=s.role_generation_id
             JOIN task_end_attempts e ON e.attempt_id=g.attempt_id
             JOIN recovery_records r ON r.session_id=s.id AND r.attempt_id=e.attempt_id
             WHERE s.id=?1 AND g.id=?2 AND s.transcript_epoch=?3 AND e.phase!='ended'
               AND r.state='attention_required' AND r.process_identity_json=s.process_identity_json
               AND json_extract(r.detail_json,'$.kind')='graceful_stop_deadline'
               AND json_extract(r.detail_json,'$.role_generation_id')=g.id
               AND json_extract(r.detail_json,'$.transcript_epoch')=s.transcript_epoch
               AND json_extract(r.detail_json,'$.interrupt_requested_at')=s.interrupt_requested_at
               AND json_extract(s.recovery_anchor_json,'$.boot_identity')=s.launch_boot_identity
               AND json_extract(s.recovery_anchor_json,'$.pid')=s.recovery_root_pid
               AND json_extract(s.recovery_anchor_json,'$.process_group_id')=s.recovery_process_group_id
               AND s.status IN ('interrupt_requested','recovery_required') AND s.desired_running=0",
            rusqlite::params![session,generation,epoch], |r| Ok((r.get(0)?,r.get(1)?)))
            .context("The End stop decision no longer matches this invocation.")?;
        let process: ProcessIdentity = serde_json::from_str(&raw)?;
        let anchor: ProcessGenerationAnchor = serde_json::from_str(&anchor)?;
        if serde_json::to_value(&process)? != *expected
            || process.pid <= 1
            || process.process_group_id <= 1
            || process.process_group_id != anchor.process_group_id
            || anchor.pid as i32 != anchor.process_group_id
            || anchor.native_start_marker.trim().is_empty()
        {
            bail!("The End stop target changed. Refresh recovery.")
        }
        Ok((process, anchor))
    }

    fn signal_target(
        &self,
        target: &StopTarget,
        attached: Option<&SessionHandle>,
        signal: libc::c_int,
        schedule: Option<(&crate::domain::ScheduleNativeStopTarget, &str)>,
    ) -> Result<()> {
        let generation = StopGeneration::observe(target)?;
        let boot = system_boot_identity()?;
        let inventory = self.process_inventory(Stage::SessionInventory)?;
        let leader = &target.leader;
        let process = &target.process;
        self.select_stop_group(target, attached, &boot, &inventory)?;
        if !same_process_start(
            &start_marker_for(process.pid, Stage::SessionPid)?,
            &process.native_start_marker,
        ) || !same_process_start(
            &start_marker_for(leader.pid, Stage::SessionPid)?,
            &leader.native_start_marker,
        ) {
            bail!("The recorded process generation changed before Stop.")
        }
        let sessions = self
            .sessions
            .read()
            .map_err(|_| anyhow!("session registry poisoned"))?;
        let mut child = match (sessions.get(&target.session), attached) {
            (Some(SessionEntry::Attached(current)), Some(handle))
                if std::ptr::eq(current.as_ref(), handle) && target.matches(handle) =>
            {
                Some(
                    handle
                        .child
                        .lock()
                        .map_err(|_| anyhow!("provider child lock poisoned"))?,
                )
            }
            (None, None) => None,
            _ => bail!("The terminal attachment changed before Stop."),
        };
        if let Some(child) = &mut child {
            if child.process_id() != Some(leader.pid) || child.try_wait()?.is_some() {
                bail!("The attached leader is no longer active.")
            }
        }
        let mut connection = self.store.lock()?;
        let db = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        target.recheck(&db)?;
        if target.recovery.is_some() {
            target.require_recovery(&db)?;
        }
        if let Some((scheduled, reservation)) = schedule {
            if !crate::recipes::schedule_stop_is_current_in(&db, &scheduled.binding)?
                || !db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM audit_events e JOIN recipe_schedule_stop_targets t
                   ON t.id=json_extract(e.detail_json,'$.target') AND t.session_id=e.entity_id
                 JOIN recipe_schedule_fires f ON f.id=t.occurrence_id
                 WHERE e.id=?1 AND t.id=?2 AND t.status!='quiescent'
                   AND json_extract(e.detail_json,'$.requested_at')=f.stop_requested_at
                   AND json_extract(e.detail_json,'$.force')=?3)",
                    rusqlite::params![reservation, scheduled.id, signal == libc::SIGKILL],
                    |row| row.get::<_, bool>(0),
                )?
            {
                bail!("Scheduled stop target changed before delivery.")
            }
        }
        // Store contention can outlive a detached leader. Only direct kernel
        // observations belong between writer admission and the signal.
        let group = leader.process_group_id;
        if unsafe { libc::getpgid(process.pid as libc::pid_t) } != group
            || unsafe { libc::getpgid(leader.pid as libc::pid_t) } != group
        {
            bail!("The recorded process group changed before Stop.")
        }
        generation.require_unchanged(&StopGeneration::observe(target)?)?;
        if unsafe { libc::killpg(group, signal) } != 0 {
            return Err(std::io::Error::last_os_error()).context(GroupSignalFailed);
        }
        Ok(())
    }

    pub(super) fn select_stop_group(
        &self,
        target: &StopTarget,
        attached: Option<&SessionHandle>,
        boot: &str,
        inventory: &[ProcessInfo],
    ) -> Result<()> {
        let leader = &target.leader;
        let process = &target.process;
        if boot != leader.boot_identity {
            bail!("The recorded process generation changed before Stop.")
        }
        // Refusing the signal must not lose a member that this inventory saw first.
        self.retain_stop_members(target, attached, inventory)?;
        if !inventory.iter().any(|row| {
            row.pid == leader.pid
                && row.pgid == leader.process_group_id
                && same_process_start(&row.start, &leader.native_start_marker)
        }) || !inventory.iter().any(|row| {
            row.pid == process.pid
                && row.pgid == leader.process_group_id
                && (process.pid == leader.pid || row.ppid == leader.pid)
                && same_process_start(&row.start, &process.native_start_marker)
        }) {
            bail!("The recorded process generation changed before Stop.")
        }
        Ok(())
    }

    pub(super) fn retain_stop_members(
        &self,
        target: &StopTarget,
        attached: Option<&SessionHandle>,
        inventory: &[ProcessInfo],
    ) -> Result<()> {
        if let Some(handle) = attached {
            if !target.matches(handle) {
                bail!("The terminal attachment changed before Stop.")
            }
            return self.observe_members(handle, inventory);
        }
        let recorded = self.store.session_members(
            &target.session,
            &target.epoch,
            &serde_json::to_string(&target.process)?,
        )?;
        self.retain_owned_members(
            &target.session,
            &target.epoch,
            &target.process,
            &target.leader,
            &recorded,
            inventory,
        )?;
        Ok(())
    }

    pub(crate) fn interrupt_setup_manager(
        &self,
        session_id: &str,
        reviewed: Option<StopTarget>,
        control: &str,
        operation: &str,
        retry: bool,
    ) -> Result<InterruptOutcome> {
        let handle = self.handle(session_id)?;
        let mut first_stop = handle
            .first_stop_requested_at
            .lock()
            .map_err(|_| anyhow!("session stop-state lock poisoned"))?;
        let mut target = reviewed.context("The setup manager changed before Stop.")?;
        target.setup_stop = Some(serde_json::json!([control, operation]).to_string());
        if target != self.attached_stop_target(&handle)? {
            bail!("The setup manager stop request changed. Refresh setup.")
        }
        if !retry && (first_stop.is_some() || target.requested_at.is_some()) {
            bail!("The prior manager Stop is awaiting confirmation. Check Watch.")
        }
        if target.requested_at.is_none() {
            self.reserve_interrupt(&mut target)?;
        }
        first_stop.get_or_insert_with(Instant::now);
        self.signal_reserved(&handle, target)?;

        Ok(InterruptOutcome::Requested)
    }

    pub(crate) fn request_manager_service_stop(
        &self,
        attempt_id: &str,
        phase: &str,
        receipt: &crate::store::ManagerServiceStopReceipt,
    ) -> Result<InterruptOutcome> {
        let handle = self.handle(&receipt.session_id)?;
        if !handle.owner.is_role_generation(&receipt.generation_id)
            || handle.transcript_epoch != receipt.transcript_epoch
        {
            return Ok(InterruptOutcome::Stale);
        }
        let mut first_stop = handle
            .first_stop_requested_at
            .lock()
            .map_err(|_| anyhow!("session stop-state lock poisoned"))?;
        if first_stop.is_some() {
            return Ok(InterruptOutcome::AlreadyRequested);
        }
        let target = self.attached_stop_target(&handle)?;
        match self
            .store
            .claim_manager_service_stop(attempt_id, phase, receipt)?
        {
            crate::store::ManagerServiceStopClaim::Stale => Ok(InterruptOutcome::Stale),
            crate::store::ManagerServiceStopClaim::AlreadyRequested => {
                Ok(InterruptOutcome::AlreadyRequested)
            }
            crate::store::ManagerServiceStopClaim::Claimed => {
                *first_stop = Some(std::time::Instant::now());
                self.signal_reserved(&handle, target)?;
                Ok(InterruptOutcome::Requested)
            }
        }
    }

    pub(crate) fn request_setup_retained_first_turn_stop(
        &self,
        receipt: &crate::store::SetupRetainedFirstTurnStopReceipt,
    ) -> Result<InterruptOutcome> {
        let handle = self.handle(&receipt.session_id)?;
        if !handle.owner.is_role_generation(&receipt.generation_id)
            || handle.transcript_epoch != receipt.transcript_epoch
            || serde_json::to_string(&handle.process)? != receipt.process_identity_json
        {
            return Ok(InterruptOutcome::Stale);
        }
        let mut first_stop = handle
            .first_stop_requested_at
            .lock()
            .map_err(|_| anyhow!("session stop-state lock poisoned"))?;
        if first_stop.is_some() {
            return Ok(InterruptOutcome::AlreadyRequested);
        }
        let target = self.attached_stop_target(&handle)?;
        match self.store.claim_setup_retained_first_turn_stop(receipt)? {
            crate::store::ManagerServiceStopClaim::Stale => Ok(InterruptOutcome::Stale),
            crate::store::ManagerServiceStopClaim::AlreadyRequested => {
                Ok(InterruptOutcome::AlreadyRequested)
            }
            crate::store::ManagerServiceStopClaim::Claimed => {
                *first_stop = Some(std::time::Instant::now());
                deliver_setup_retained_first_turn_signal(
                    &self.store,
                    &receipt.session_id,
                    &receipt.transcript_epoch,
                    handle.process.process_group_id,
                    |_| {
                        self.signal_reserved(&handle, target)
                            .map_err(std::io::Error::other)
                    },
                )?;
                Ok(InterruptOutcome::Requested)
            }
        }
    }
}
