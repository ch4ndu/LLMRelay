#[cfg(test)]
use super::AFTER_KEYBOARD_RELEASE;
use super::{
    attachment_matches_handle, start_marker_for, AttachmentPoll, InputEvidence, InputOutcome,
    Supervisor, TerminalEffectUncertain,
};
use crate::diagnostics::baseline::Stage;
use crate::domain::{same_process_start, AttachmentBinding};
use crate::store::{CmuxControl, InputLeasePurpose, Store};
use crate::transcript::{self, Continuity};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{Duration, Utc};
use portable_pty::PtySize;
use std::io::Write;

impl Supervisor {
    pub fn acquire_input(
        &self,
        session_id: &str,
        owner_id: &str,
        seconds: i64,
    ) -> Result<(String, String)> {
        self.acquire_input_for(
            InputLeasePurpose::HumanControl,
            session_id,
            owner_id,
            seconds,
        )
    }

    pub(crate) fn acquire_input_for(
        &self,
        purpose: InputLeasePurpose<'_>,
        session_id: &str,
        owner_id: &str,
        seconds: i64,
    ) -> Result<(String, String)> {
        if !(1..=300).contains(&seconds) {
            bail!("input lease duration must be between 1 and 300 seconds")
        }
        let handle = self.handle(session_id)?;
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        let binding = self.live_attachment_binding_locked(&handle, None)?;
        if let InputLeasePurpose::Persistent(control) = purpose {
            if control.binding != &binding {
                return Err(crate::store::CmuxControlChanged.into());
            }
        }
        let secret = crate::auth::issue_secret();
        let process_json = serde_json::to_string(&binding.process)?;
        let expires_at = (Utc::now() + Duration::seconds(seconds)).to_rfc3339();
        self.store.acquire_input_lease_for(
            purpose,
            session_id,
            &secret,
            owner_id,
            &process_json,
            &binding.role_generation_id,
            &expires_at,
        )?;
        // Automated guidance uses a lease too, but does not take the keyboard
        // back from a helper the operator already returned.
        if !matches!(purpose, InputLeasePurpose::AutomatedGuidance) {
            if let Some(helper) = handle
                .role_mcp_helper
                .lock()
                .map_err(|_| anyhow!("role helper state poisoned"))?
                .as_mut()
            {
                helper.keyboard_returned = false;
            }
        }
        Ok((secret, expires_at))
    }

    pub fn establish_attachment(&self, session_id: &str) -> Result<AttachmentBinding> {
        self.establish_attachment_for_guidance(session_id, None)
    }

    pub(super) fn establish_attachment_for_guidance(
        &self,
        session_id: &str,
        guidance_id: Option<&str>,
    ) -> Result<AttachmentBinding> {
        #[cfg(test)]
        if let Some(binding) = self
            .synthetic_attachments
            .read()
            .map_err(|_| anyhow!("synthetic attachment test seam lock poisoned"))?
            .get(session_id)
            .cloned()
        {
            self.store
                .verify_attachment_binding_for_guidance(&binding, guidance_id)?;
            return Ok(binding);
        }
        let handle = self.handle(session_id)?;
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        self.live_attachment_binding_locked(&handle, guidance_id)
    }

    pub fn renew_input(
        &self,
        binding: &AttachmentBinding,
        lease_secret: &str,
        seconds: i64,
    ) -> Result<String> {
        self.renew_bound_input(binding, lease_secret, seconds, None)
    }

    pub(crate) fn renew_bound_input(
        &self,
        binding: &AttachmentBinding,
        lease_secret: &str,
        seconds: i64,
        control: Option<CmuxControl<'_>>,
    ) -> Result<String> {
        if !(1..=300).contains(&seconds) {
            bail!("input lease duration must be between 1 and 300 seconds")
        }
        let handle = self.attachment_handle(binding, None)?;
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        self.verify_attachment_binding_locked(&handle, binding, None)?;
        let expires_at = (Utc::now() + Duration::seconds(seconds)).to_rfc3339();
        self.store.renew_bound_input_lease(
            &binding.session_id,
            lease_secret,
            &serde_json::to_string(&binding.process)?,
            &binding.role_generation_id,
            &expires_at,
            control,
        )?;
        Ok(expires_at)
    }

    pub fn takeover_input(
        &self,
        binding: &AttachmentBinding,
        owner_id: &str,
        seconds: i64,
    ) -> Result<(String, String)> {
        if !(1..=300).contains(&seconds) {
            bail!("input lease duration must be between 1 and 300 seconds")
        }
        let handle = self.attachment_handle(binding, None)?;
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        self.verify_attachment_binding_locked(&handle, binding, None)?;
        let secret = crate::auth::issue_secret();
        let expires_at = (Utc::now() + Duration::seconds(seconds)).to_rfc3339();
        self.store.takeover_input_lease(
            &binding.session_id,
            &secret,
            owner_id,
            &serde_json::to_string(&binding.process)?,
            &binding.role_generation_id,
            &expires_at,
            &uuid::Uuid::new_v4().to_string(),
        )?;
        if let Some(helper) = handle
            .role_mcp_helper
            .lock()
            .map_err(|_| anyhow!("role helper state poisoned"))?
            .as_mut()
        {
            helper.keyboard_returned = false;
        }
        Ok((secret, expires_at))
    }

    pub fn attachment_transcript(
        &self,
        binding: &AttachmentBinding,
        after_epoch: Option<&str>,
        after_sequence: u64,
        limit_bytes: usize,
    ) -> Result<crate::domain::TranscriptPage> {
        Ok(self
            .attachment_poll(binding, after_epoch, after_sequence, limit_bytes, &mut None)?
            .page)
    }

    pub(crate) fn attachment_poll(
        &self,
        binding: &AttachmentBinding,
        after_epoch: Option<&str>,
        after_sequence: u64,
        limit_bytes: usize,
        replay: &mut Option<transcript::AttachmentCursor>,
    ) -> Result<AttachmentPoll> {
        let mut cursor = replay.take();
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
        let mut access = match self.store.attachment_transcript_access(binding) {
            Ok(access) => access,
            Err(error) => {
                let Some(handle) = handle
                    .as_ref()
                    .filter(|h| attachment_matches_handle(binding, h))
                else {
                    return Err(error);
                };
                self.reconcile_attachment_exit_locked(handle)?;
                if handle.reader.root_exit.get().is_none() {
                    return Err(error);
                }
                self.store.draining_transcript_access(binding)?
            }
        };
        // An established connection may read its exact completed binding
        // after retirement. Live and draining access still need the handle.
        if let Some(handle) = &handle {
            if !attachment_matches_handle(binding, handle) {
                bail!("terminal attachment binding no longer matches this service session")
            }
        } else if !matches!(
            access,
            crate::store::AttachmentTranscriptAccess::CaptureComplete { .. }
        ) {
            bail!(
                "session {} is not attached to this service boot",
                binding.session_id
            )
        }
        if matches!(access, crate::store::AttachmentTranscriptAccess::Live) {
            let handle = handle
                .as_ref()
                .context("live terminal attachment is unavailable")?;
            if let Err(live_error) = self.verify_process(handle) {
                self.reconcile_attachment_exit_locked(handle)?;
                access = self.store.attachment_transcript_access(binding)?;
                if handle.reader.root_exit.get().is_some()
                    && matches!(access, crate::store::AttachmentTranscriptAccess::Live)
                {
                    access = crate::store::AttachmentTranscriptAccess::CaptureDraining;
                }

                if matches!(access, crate::store::AttachmentTranscriptAccess::Live) {
                    return Err(live_error);
                }
            }
        }
        let completed = match access {
            crate::store::AttachmentTranscriptAccess::CaptureComplete { sequence } => {
                Some(sequence)
            }
            crate::store::AttachmentTranscriptAccess::Live
            | crate::store::AttachmentTranscriptAccess::CaptureDraining => None,
        };
        let (page, stamp) = transcript::poll_attachment(
            &self.transcripts_root,
            &binding.session_id,
            &binding.transcript_epoch,
            after_epoch,
            after_sequence,
            limit_bytes,
            Some(transcript::AttachmentRead {
                binding,
                completed,
                cursor: &mut cursor,
            }),
        )?;
        let reader = handle.as_ref().map(|h| &h.reader);
        let private_output = reader.is_some_and(|r| r.private_output);
        if private_output
            && (after_sequence != 0
                || page.next_sequence != 0
                || page.has_more
                || !page.frames.is_empty())
        {
            bail!("Cannot verify private terminal output. Reconnect before typing.")
        }
        let stamp = if matches!(access, crate::store::AttachmentTranscriptAccess::Live) {
            let reader = reader.context("live terminal attachment is unavailable")?;
            let live = stamp.filter(|s| reader.healthy(s));
            if live.is_none() && reader.active() {
                bail!("Terminal output changed. Reopen Watch and replay the output.")
            }
            live
        } else {
            None
        };
        *replay = cursor;
        Ok(AttachmentPoll {
            page,
            stamp,
            private_output,
        })
    }

    pub fn write_input(&self, session_id: &str, lease_secret: &str, bytes: &[u8]) -> Result<()> {
        let binding = self.establish_attachment(session_id)?;
        self.write_attachment_input(&binding, lease_secret, bytes)
    }

    pub(crate) fn write_guidance_input(
        &self,
        session_id: &str,
        lease_secret: &str,
        guidance_id: &str,
        bytes: &[u8],
    ) -> Result<()> {
        {
            let connection = self.store.lock()?;
            crate::store::preflight_report_reminder(&connection, guidance_id)?;
        }
        let binding = self.establish_attachment_for_guidance(session_id, Some(guidance_id))?;
        self.write_bound_input(&binding, lease_secret, bytes, Some(guidance_id), None, None)
            .map(|_| ())
    }

    pub fn write_attachment_input(
        &self,
        binding: &AttachmentBinding,
        lease_secret: &str,
        bytes: &[u8],
    ) -> Result<()> {
        self.write_bound_input(binding, lease_secret, bytes, None, None, None)
            .map(|_| ())
    }

    pub(crate) fn write_bound_input(
        &self,
        binding: &AttachmentBinding,
        lease_secret: &str,
        bytes: &[u8],
        guidance_id: Option<&str>,
        control: Option<CmuxControl<'_>>,
        evidence: Option<InputEvidence<'_>>,
    ) -> Result<InputOutcome> {
        if bytes.len() > 64 * 1024 {
            bail!("one input write is limited to 64 KiB")
        }
        let reminder = {
            let connection = self.store.lock()?;
            match guidance_id {
                Some(id) if crate::store::is_report_reminder(&connection, id)? => {
                    Some(id.to_owned())
                }
                _ => Store::reminder_guidance_for_lease(&connection, &binding.session_id)?,
            }
        };
        if control.is_some() && (reminder.is_some() || guidance_id.is_some()) {
            return Err(crate::store::InputLeaseLost.into());
        }
        let handle = self.attachment_handle(binding, reminder.as_deref())?;
        let mut boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        self.verify_attachment_binding_locked(&handle, binding, reminder.as_deref())?;
        let human = reminder.is_none() && guidance_id.is_none();
        let check = |wait| match &evidence {
            Some(proof) if human && !bytes.is_empty() => {
                handle.reader.check(proof, &binding.transcript_epoch, wait)
            }
            _ => Ok(Continuity::Current),
        };
        let mut next = *boundary;
        let submitted = human && next.has_submission(bytes);
        let mut attempted = false;
        let mut write = |reserved| {
            let mut input = handle
                .input
                .lock()
                .map_err(|_| anyhow!("PTY input lock poisoned"))?;
            // Admission linearizes with capture here. No database or transcript
            // guard survives into the possibly partial PTY write.
            InputOutcome::admit(reserved, check(true)?, || {
                attempted = true;
                let result = input.write_all(bytes).and_then(|_| input.flush());
                if human {
                    next.uncertain |= result.is_err();
                    *boundary = next;
                }
                result?;
                Ok(())
            })
        };
        if submitted {
            if evidence.is_none() && control.is_none() {
                return self
                    .store
                    .write_keyboard_submission(binding, lease_secret, || write(false).map(|_| ()))
                    .map(|()| InputOutcome::Written);
            }
            let result =
                self.store
                    .write_bound_submission(binding, lease_secret, control, check, write);
            return if attempted && control.is_some() {
                result.context(TerminalEffectUncertain)
            } else {
                result
            };
        }
        if let Some(guidance) = reminder {
            if !self.native_idle_ready(&binding.session_id)? {
                return Err(crate::store::ReportReminderRefused(
                    "The reminder was cancelled because native work is still active.".into(),
                )
                .into());
            }
            crate::store::verify_reminder_input(
                &mut self.store.admission_connection()?,
                binding,
                lease_secret,
                &guidance,
            )?;
        } else if control.is_some() {
            self.store
                .verify_bound_input(binding, lease_secret, control)?;
        } else {
            self.store.verify_attachment_input(binding, lease_secret)?;
        }
        let result = write(false);
        if attempted && control.is_some() {
            result.context(TerminalEffectUncertain)
        } else {
            result
        }
    }

    pub fn release_input(&self, session_id: &str, lease_secret: &str) -> Result<()> {
        let binding = self.establish_attachment(session_id)?;
        self.release_attachment_input(&binding, lease_secret)
    }

    pub fn release_attachment_input(
        &self,
        binding: &AttachmentBinding,
        lease_secret: &str,
    ) -> Result<()> {
        let handle = self.attachment_handle(binding, None)?;
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        self.verify_attachment_binding_locked(&handle, binding, None)?;
        self.store
            .release_input_lease(&binding.session_id, lease_secret)
    }

    pub(crate) fn release_rejected_cmux_input(
        &self,
        binding: &AttachmentBinding,
        owner: &str,
        lease: &str,
        surface: &str,
        boot: &str,
        revision: i64,
        reason: &str,
    ) -> Result<bool> {
        let handle = self.attached_handle(&binding.session_id)?;
        let _io = handle
            .as_ref()
            .map(|handle| handle.io_boundary.lock())
            .transpose()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        self.store
            .release_rejected_cmux_input(binding, owner, lease, surface, boot, revision, reason)
    }

    pub fn resize(&self, session_id: &str, lease_secret: &str, rows: u16, cols: u16) -> Result<()> {
        let binding = self.establish_attachment(session_id)?;
        self.resize_attachment(&binding, lease_secret, rows, cols)
    }

    pub fn resize_attachment(
        &self,
        binding: &AttachmentBinding,
        lease_secret: &str,
        rows: u16,
        cols: u16,
    ) -> Result<()> {
        self.resize_bound_attachment(binding, lease_secret, rows, cols, None)
    }

    pub(crate) fn resize_bound_attachment(
        &self,
        binding: &AttachmentBinding,
        lease_secret: &str,
        rows: u16,
        cols: u16,
        control: Option<CmuxControl<'_>>,
    ) -> Result<()> {
        if !(10..=300).contains(&rows) || !(20..=500).contains(&cols) {
            bail!("terminal size must be 10..300 rows and 20..500 columns")
        }
        let handle = self.attachment_handle(binding, None)?;
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        self.verify_attachment_binding_locked(&handle, binding, None)?;
        self.store
            .verify_bound_input(binding, lease_secret, control)?;
        let result = handle
            ._master
            .lock()
            .map_err(|_| anyhow!("PTY master lock poisoned"))?
            .as_ref()
            .context("This session has no terminal to resize")?
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            });
        if control.is_some() {
            result.context(TerminalEffectUncertain)
        } else {
            result
        }
    }

    /// Record an explicit human handback for this helper generation. Disconnect,
    /// EOF, lease expiry and guidance cleanup use release_attachment_input.
    pub(crate) fn return_operator_input(
        &self,
        binding: &AttachmentBinding,
        lease: &str,
    ) -> Result<()> {
        self.return_bound_input(binding, &mut Some(lease.to_owned()), None)
    }

    pub(crate) fn return_bound_input(
        &self,
        binding: &AttachmentBinding,
        local_lease: &mut Option<String>,
        control: Option<crate::store::CmuxControl<'_>>,
    ) -> Result<()> {
        let lease = local_lease
            .as_deref()
            .context("This attachment has no keyboard lease.")?;
        let handle = self.attachment_handle(binding, None)?;
        let _io = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        self.verify_attachment_binding_locked(&handle, binding, None)?;
        let mut listed = handle
            .role_mcp_helper
            .lock()
            .map_err(|_| anyhow!("role helper state poisoned"))?;
        if listed.is_none() && control.is_none() {
            return self.store.release_input_lease(&binding.session_id, lease);
        }
        self.store.return_helper_input(binding, lease, control)?;
        // The release committed even if helper validation or the PTY write fails.
        *local_lease = None;
        #[cfg(test)]
        if let Some(after_release) = AFTER_KEYBOARD_RELEASE.take() {
            after_release()?;
        }
        let Some(helper) = listed.as_mut() else {
            return Ok(());
        };
        if !start_marker_for(helper.identity.pid, Stage::RolePid)
            .is_ok_and(|start| same_process_start(&start, &helper.identity.native_start_marker))
        {
            *listed = None;
            bail!("The AGY role helper disconnected. Reattach and open /mcp to reconnect it before returning keyboard control.");
        }
        helper.keyboard_returned = true;
        drop(listed);
        let mut agy = handle
            .agy_turn
            .lock()
            .map_err(|_| anyhow!("AGY turn state poisoned"))?;
        if let Some(turn) = agy.as_mut().filter(|turn| !turn.submitted) {
            let folders = self.task_git_denials(
                &binding.session_id,
                &binding.transcript_epoch,
                &handle.owner,
                None,
            );
            self.check_spawn_target(&binding.session_id, &binding.transcript_epoch, None)?;
            folders?;
            // A failed or partial PTY write is ambiguous. Never replay the marker.
            turn.submitted = true;
            let mut input = handle
                .input
                .lock()
                .map_err(|_| anyhow!("PTY input lock poisoned"))?;
            input.write_all(turn.marker.as_bytes())?;
            input.flush()?;
            input.write_all(b"\r")?;
            input.flush()?;
        }
        Ok(())
    }
}
