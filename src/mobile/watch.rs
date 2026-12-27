use super::*;
use crate::domain::SessionOwner;
use crate::supervisor::ProcessSnapshot;
use crate::transcript::PlainTerminalText;
use crate::{store, transcript, workflow};
use std::path::Path;

#[derive(PartialEq)]
pub(super) struct Role {
    pub id: String,
    name: String,
    provider: String,
    session: String,
    epoch: String,
    at: i64,
}

pub(super) fn active(db: &Connection, task: &str, live: &ProcessSnapshot) -> Result<Vec<Role>> {
    let ProcessSnapshot::Read(invocations) = live else {
        return Err(Failure::Blocked.into());
    };
    let mut statement = db.prepare(&format!(
        "SELECT g.id,g.role,g.provider,s.id,s.transcript_epoch,s.process_identity_json,s.updated_at,a.id
         FROM tasks t JOIN attempts a ON a.task_id=t.id JOIN role_generations g ON g.attempt_id=a.id
         JOIN sessions s ON s.role_generation_id=g.id
         WHERE t.id=?1 AND t.lifecycle='in_progress' AND a.status IN ('running','needs_input')
         AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
         AND {} AND s.launch_state='started' AND s.interrupt_requested_at IS NULL
         AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=t.id)
         AND NOT EXISTS(SELECT 1 FROM sessions other WHERE other.role_generation_id=g.id AND other.status='running' AND other.id!=s.id)
         AND EXISTS(SELECT 1 FROM role_credentials WHERE role_generation_id=g.id AND revoked_at IS NULL)
         ORDER BY g.role,g.lane_id LIMIT 65",summary::EFFECTIVE))?;
    let mut rows = statement.query([task])?;
    let mut roles = vec![];
    while let Some(row) = rows.next()? {
        let generation: String = row.get(0)?;
        let session: String = row.get(3)?;
        let epoch: String = row.get(4)?;
        let identity: Option<String> = row.get(5)?;
        if !invocations.iter().any(|live| {
            live.session_id == session
                && live.transcript_epoch == epoch
                && matches!(&live.owner,SessionOwner::RoleGeneration(id) if id==&generation)
                && Some(&live.process_identity_json) == identity.as_ref()
        }) || store::provider_failure_hold_for_session(db, &session)?.is_some()
            || store::require_session_failure_stop_released(db, &session).is_err()
        {
            continue;
        }
        ensure!(roles.len() < 64, Failure::Blocked);
        let id = json_hash(&(
            task,
            row.get::<_, String>(7)?,
            generation,
            &session,
            &epoch,
            identity,
        ))?;
        roles.push(Role {
            id,
            session,
            epoch,
            name: plain(&row.get::<_, String>(1)?),
            provider: plain(&row.get::<_, String>(2)?),
            at: summary::millis(&row.get::<_, String>(6)?)?,
        });
    }
    Ok(roles)
}

fn progress(db: &Connection, task: &str, data: &mut Value) -> Result<()> {
    if let Some(attempt) = latest(db, task)? {
        if let Some((at, event)) = workflow::mobile::progress(db, &attempt, task)? {
            if event
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_'))
            {
                data["progress"] = json!(plain(&event));
                data["at"] = json!(summary::millis(&at)?);
            }
        }
        let mut groups = db.prepare(
            "SELECT label,COUNT(*),MAX(at) FROM (
                SELECT 'Saved results' label,created_at at FROM snapshots
                 WHERE attempt_id=?1 AND complete=1 AND kind IN ('candidate','accepted')
                UNION ALL SELECT 'Finished reviews',updated_at FROM review_requests
                 WHERE attempt_id=?1 AND delivery_state='finished'
                UNION ALL SELECT 'Finished checks',finished_at FROM check_runs
                 WHERE attempt_id=?1 AND status='finished' AND finished_at IS NOT NULL
             ) GROUP BY label ORDER BY MAX(at) DESC",
        )?;
        let mut rows = groups.query([attempt])?;
        let mut activity = vec![];
        while let Some(row) = rows.next()? {
            activity.push(
                json!({"label":row.get::<_,String>(0)?,"count":row.get::<_,u64>(1)?,
                "at":summary::millis(&row.get::<_,String>(2)?)?}),
            );
        }
        data["activity"] = json!(activity);
    }
    Ok(())
}

pub(super) fn roles(call: &Call<'_>, task: &str) -> Result<Value> {
    let live = call.app.supervisor.process_snapshot()?;
    call.read(|db, _, _| {
        let items: Vec<_> = active(db, task, &live)?
            .into_iter()
            .map(|role| json!({"id":role.id,"label":role.name,"status":role.provider,"at":role.at}))
            .collect();
        let mut data = json!({"items":items});
        progress(db, task, &mut data)?;
        Ok(data)
    })
}

pub(super) fn excerpt(
    call: &Call<'_>,
    task: &str,
    id: &str,
    after: u64,
    recent: bool,
) -> Result<Value> {
    ensure!(
        call.intent.is_none()
            && id.len() == 64
            && after <= i64::MAX as u64
            && (!recent || after == 0),
        Failure::Invalid
    );
    let find = |db: &Connection, live: &ProcessSnapshot| {
        active(db, task, live)?
            .into_iter()
            .find(|role| role.id == id)
            .context(Failure::Replaced)
    };
    let live = call.app.supervisor.process_snapshot()?;
    let role = select(call, |db| find(db, &live))?;
    let root = &call.app.paths.transcripts;
    let mut data = match output_page(root, &role.session, &role.epoch, after, recent) {
        Ok(page) => page,
        Err(error) if error.is::<Failure>() => return Err(error),
        Err(_) => json!({"notice":"unavailable","after":after}),
    };
    data["name"] = json!(role.name);
    let live = call.app.supervisor.process_snapshot()?;
    call.read(|db, _, _| {
        find(db, &live)?;
        progress(db, task, &mut data)?;
        Ok(data)
    })
}

pub(super) fn output_page(
    root: &Path,
    session: &str,
    epoch: &str,
    after: u64,
    recent: bool,
) -> Result<Value> {
    let after = if recent {
        transcript::current_watermark(root, session)?
            .filter(|mark| mark.epoch == epoch)
            .map_or(0, |mark| mark.sequence.saturating_sub(12))
    } else {
        after
    };
    let cursor = if !recent && after > 0 {
        transcript::watch_cursor(root, session, epoch, after)?
    } else {
        None
    };
    if let Some(gap) = cursor.as_ref().and_then(|current| current.gap) {
        return Ok(json!({"text":"","gap":gap,"after":after,"more":false}));
    }
    let mut decoder = PlainTerminalText::default();
    let mut line_start = true;
    let mut prefix_gap = false;
    let page = transcript::read_history_page_with_prefix(
        root,
        session,
        epoch,
        after,
        16 * 1024,
        |prefix| {
            // A control string can start many frames before the cursor.
            // Retain only decoder state and the last visible line boundary.
            let mut previous = 0_u64;
            for (frame, _) in prefix {
                if !frame.gap && previous.checked_add(1) != Some(frame.sequence) {
                    decoder = PlainTerminalText::after_gap();
                    line_start = false;
                    prefix_gap = true;
                }
                previous = frame.sequence;
                if frame.gap || !decoder.push_frame(frame, &mut |c| line_start = c == '\n') {
                    decoder = PlainTerminalText::after_gap();
                    line_start = false;
                    prefix_gap = true;
                }
            }
        },
    )?;
    ensure!(
        page.next_epoch.as_deref() == Some(epoch)
            && page
                .frames
                .iter()
                .all(|f| f.gap || (f.epoch == epoch && f.sequence > after)),
        Failure::Replaced
    );
    // Pending formatting and UTF-8 state travel with the decoder. Only
    // visible text before the cursor can make the first line incomplete.
    let unknown_start = decoder.take_pending_cr() || !line_start;
    let (text, omitted) = project_frames(decoder, &page.frames, after, unknown_start);
    let gap = omitted || (prefix_gap && unknown_start) || (recent && after > 0);
    if text.is_empty() && !page.has_more && page.next_sequence == after {
        if let Some(cursor) = cursor {
            cursor.remember(gap);
        }
    }
    Ok(json!({"text":text,"gap":gap,"after":page.next_sequence,"more":page.has_more}))
}

pub(super) fn project_frames(
    mut decoder: PlainTerminalText,
    frames: &[crate::domain::TranscriptFrame],
    after: u64,
    unknown_start: bool,
) -> (String, bool) {
    let mut omitted = false;
    let mut text = String::new();
    let chunks =
        frames.chunk_by(|a, b| !a.gap && !b.gap && a.sequence.checked_add(1) == Some(b.sequence));
    for (index, chunk) in chunks.enumerate() {
        let discontinuity =
            index > 0 || chunk[0].gap || after.checked_add(1) != Some(chunk[0].sequence);
        if discontinuity {
            decoder = PlainTerminalText::after_gap();
            omitted = true;
        }
        if chunk[0].gap {
            continue;
        }
        if chunk.iter().any(|frame| frame.data.len() > 65536) {
            omitted = true;
            continue;
        }
        let mut decoded = String::new();
        if !chunk
            .iter()
            .all(|frame| decoder.push_frame(frame, &mut |c| decoded.push(c)))
        {
            omitted = true;
            continue;
        }
        omitted |= !decoder.at_text_boundary();
        // Page edges can cut through a private value or an escape sequence.
        let mut lines = decoded.split_terminator('\n');
        if unknown_start || discontinuity {
            omitted |= lines.next().is_some_and(|line| !line.is_empty());
        }
        if decoded.to_ascii_lowercase().contains("private key") {
            omitted = true;
            continue;
        }
        let mut lines = lines.peekable();
        while let Some(line) = lines.next() {
            if lines.peek().is_none() && !decoded.ends_with('\n') {
                omitted = true;
                break;
            }
            let safe = plain(line);
            if text.len() + safe.len() + 1 > 8192 {
                omitted = true;
                break;
            }
            if safe == HIDDEN
                || safe.contains('\u{fffd}')
                || safe.contains("[recorded output frame")
            {
                omitted = true;
                continue;
            }
            if safe.trim().is_empty() {
                continue;
            }
            text.push_str(&safe);
            text.push('\n');
        }
    }
    (text, omitted)
}
