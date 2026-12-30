use super::{
    compacted_transcript, encoded_frame, epoch_sequence, recorded_history_text,
    recover_incomplete_tail, recover_selection, rewrite_and_sync_active, session_coordinator,
    transcript_path, AttachmentCursor, AttachmentRead, AttachmentStamp, Checkpoint, FileIdentity,
    HistoryExport, IssuedLoss, PlainTerminalText, Reader, Record, Retention, SessionCoordination,
    SessionCoordinator, Snapshot, WatchPrefix, INCOMPLETE_OUTPUT, MAX_TRANSCRIPT_BYTES,
};
use crate::config::atomic_write;
use crate::domain::{TranscriptFrame, TranscriptPage};
use anyhow::{bail, Context, Result};
use chrono::Utc;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

impl IssuedLoss {
    fn on_page(mut after: u64, page: &Page) -> Result<Vec<Self>> {
        if page.last.is_none() {
            after = page.output.next_sequence;
        }
        let mut losses = Vec::new();
        for run in page.output.frames.chunk_by(|a, b| a.gap == b.gap) {
            if run[0].gap {
                // Bind the ordered stored records before gap-only replies normalize their epoch.
                let mut digest = Sha256::new();
                for gap in run {
                    digest.update(encoded_frame(gap)?);
                }
                losses.push(Self {
                    after,
                    digest: digest.finalize().into(),
                });
            } else {
                after = run[run.len() - 1].sequence;
            }
        }
        Ok(losses)
    }
}

impl AttachmentRead<'_> {
    fn resume(&self, path: &Path, after: u64, limit: usize) -> Option<Selection> {
        let prior = self.cursor.as_ref()?;
        let (sequence, offset) = prior.end?;
        if prior.binding != *self.binding
            || sequence != after
            || self.completed.unwrap_or_default() > prior.known_tip
        {
            return None;
        }
        let cursor = Checkpoint {
            sequence: after,
            offset,
            prefix: None,
            trailing_gap: false,
        };
        read_suffix(
            path,
            &self.binding.transcript_epoch,
            after,
            prior.file,
            cursor,
            Reader::Attachment,
            limit,
        )
        .ok()
    }

    fn observe(
        &mut self,
        state: &SessionCoordination,
        tip: u64,
        after: u64,
        page: &Page,
        start: Option<u64>,
    ) -> Result<()> {
        let file = state
            .trusted
            .context("Terminal output changed. Reopen Watch and replay the output.")?;
        let output = &page.output;
        let trailing = output.frames.last().is_some_and(|frame| frame.gap);
        let retired = state.active_writer.strong_count() == 0;
        let mut known_tip = tip.max(self.completed.unwrap_or_default());
        let retention = Retention {
            lineage: state.lineage,
            origin: state.retention_origin,
        };
        let mut losses = IssuedLoss::on_page(after, page)?;
        let previous = self.cursor.take();
        if let Some(prior) = &previous {
            if prior.binding != *self.binding {
                bail!("Terminal attachment changed. Reopen Watch and replay the output.")
            }
            known_tip = known_tip.max(prior.known_tip);
            let same_writer = !retired && state.active_writer.ptr_eq(&prior.writer);
            let same =
                (retired && file == prior.file) || (same_writer && retention == prior.retention);
            let compacted =
                same_writer && retention.compacted_since(prior.retention, tip, prior.known_tip);
            let bounded = output.has_more && output.next_sequence > after;
            // Issuing a page does not prove it arrived. Only a later request
            // beyond the warning acknowledges it.
            for loss in prior.losses.iter().filter(|loss| after <= loss.after) {
                // Lookahead can trim a gap even when the retry reaches its exact cursor.
                if output.next_sequence <= loss.after && (same || (compacted && bounded)) {
                    if !losses.iter().any(|seen| seen.after == loss.after) {
                        losses.push(*loss);
                    }
                    continue;
                }
                if same {
                    continue;
                }
                let advanced = output.frames.iter().any(|frame| {
                    !frame.gap && frame.sequence > loss.after && !frame.data.is_empty()
                });
                if !advanced || (!compacted && !losses.contains(loss)) {
                    bail!(
                        "Terminal output changed after a gap. Reconnect and replay from the start."
                    )
                }
            }
        }

        // A persisted cursor is a lower bound, never permission to advance.
        // Lookahead can leave a valid page below the tip. Only a physical
        // trailing gap discloses missing output at the end of the epoch.
        let mut end = None;
        if !output.has_more && (self.completed.is_some() || retired) {
            if output.next_sequence != tip || (tip < known_tip && !trailing) {
                bail!(INCOMPLETE_OUTPUT)
            }
            if retired {
                let offset = if trailing {
                    page.last.map(|(_, offset)| offset).or(start)
                } else {
                    Some(file.len)
                };
                end = offset.map(|offset| (tip, offset));
            }
        }
        if losses.len() > MAX_PAGE_FRAMES {
            bail!(INCOMPLETE_OUTPUT)
        }
        *self.cursor = Some(AttachmentCursor {
            binding: previous.map_or_else(|| self.binding.clone(), |prior| prior.binding),
            known_tip,
            losses,
            end,
            file,
            writer: state.active_writer.clone(),
            retention,
        });
        Ok(())
    }
}

const MAX_PAGE_FRAMES: usize = 512;
pub const MAX_HISTORY_PAGE_BYTES: usize = 512 * 1024;
const HISTORY_EXPORT_DIRECTORY: &str = "history-exports";
const MAX_HISTORY_EXPORT_BYTES: u64 = 16 * 1024 * 1024;

pub fn read_frames(
    root: &Path,
    session_id: &str,
    after_epoch: Option<&str>,
    after_sequence: u64,
    requested_bytes: usize,
) -> Result<TranscriptPage> {
    read_page(
        root,
        session_id,
        after_epoch,
        after_sequence,
        requested_bytes,
        Reader::Raw,
        None,
    )
    .map(|(page, ..)| page)
}

/// An attachment can recover at the recent tail, but never follow another epoch.
pub fn read_attachment_frames(
    root: &Path,
    session_id: &str,
    bound_epoch: &str,
    after_epoch: Option<&str>,
    after_sequence: u64,
    requested_bytes: usize,
) -> Result<TranscriptPage> {
    attachment_page(
        root,
        session_id,
        bound_epoch,
        after_epoch,
        after_sequence,
        requested_bytes,
    )
    .map(|(page, _)| page)
}

pub(crate) fn attachment_page(
    root: &Path,
    session_id: &str,
    bound_epoch: &str,
    after_epoch: Option<&str>,
    after_sequence: u64,
    requested_bytes: usize,
) -> Result<(TranscriptPage, Option<AttachmentStamp>)> {
    poll_attachment(
        root,
        session_id,
        bound_epoch,
        after_epoch,
        after_sequence,
        requested_bytes,
        None,
    )
}

pub(crate) fn poll_attachment(
    root: &Path,
    session_id: &str,
    bound_epoch: &str,
    after_epoch: Option<&str>,
    after_sequence: u64,
    requested_bytes: usize,
    attachment: Option<AttachmentRead<'_>>,
) -> Result<(TranscriptPage, Option<AttachmentStamp>)> {
    if after_epoch.is_some_and(|epoch| epoch != bound_epoch) {
        bail!("attachment transcript cursor epoch does not match its binding")
    }
    read_page(
        root,
        session_id,
        Some(bound_epoch),
        after_sequence,
        requested_bytes,
        Reader::Attachment,
        attachment,
    )
    .map(|(page, _, stamp)| (page, stamp))
}

/// History resumes at the earliest retained frame after an evicted cursor.
pub fn read_history_page(
    root: &Path,
    session_id: &str,
    epoch: &str,
    after_sequence: u64,
    limit_bytes: usize,
) -> Result<TranscriptPage> {
    read_page(
        root,
        session_id,
        Some(epoch),
        after_sequence,
        limit_bytes,
        Reader::History,
        None,
    )
    .map(|(page, ..)| page)
}

pub(crate) fn read_watch_page(
    root: &Path,
    session_id: &str,
    epoch: &str,
    after: u64,
) -> Result<(TranscriptPage, WatchPrefix)> {
    read_page(
        root,
        session_id,
        Some(epoch),
        after,
        16 * 1024,
        Reader::Watch,
        None,
    )
    .map(|(page, prefix, _)| (page, prefix))
}

impl Default for WatchPrefix {
    fn default() -> Self {
        Self {
            decoder: PlainTerminalText::default(),
            previous: 0,
            line_start: true,
            gap: false,
        }
    }
}

impl WatchPrefix {
    fn advance(&mut self, frame: &TranscriptFrame) {
        if !frame.gap && self.previous.checked_add(1) != Some(frame.sequence) {
            self.lose_boundary();
        }
        self.previous = frame.sequence;
        let line_start = &mut self.line_start;
        if frame.gap
            || !self
                .decoder
                .push_frame(frame, &mut |c| *line_start = c == '\n')
        {
            self.lose_boundary();
        }
    }

    fn lose_boundary(&mut self) {
        self.decoder = PlainTerminalText::after_gap();
        self.line_start = false;
        self.gap = true;
    }

    pub(crate) fn projection(mut self) -> (PlainTerminalText, bool, bool) {
        let unknown_start = self.decoder.take_pending_cr() || !self.line_start;
        (self.decoder, unknown_start, self.gap)
    }
}

struct Page {
    output: TranscriptPage,
    reader: Reader,
    limit: usize,
    bytes: usize,
    last: Option<(usize, u64)>,
}

impl Page {
    fn new(reader: Reader, epoch: Option<&str>, after: u64, limit: usize) -> Self {
        Self {
            output: TranscriptPage {
                frames: Vec::new(),
                next_epoch: epoch.map(str::to_owned),
                next_sequence: after,
                has_more: false,
            },
            reader,
            limit,
            bytes: 0,
            last: None,
        }
    }

    // Lookahead proves there is more, but neither it nor preceding gaps move
    // the issued boundary. The first real frame always fits, even if oversize.
    fn push(&mut self, record: Record) -> Result<bool> {
        let frames = &mut self.output.frames;
        let real = self.reader == Reader::Raw || !record.frame.gap;
        let missing = self.reader != Reader::Raw
            && real
            && self.output.next_sequence.checked_add(1) != Some(record.frame.sequence)
            && !frames.last().is_some_and(|frame| frame.gap);
        let exceeds_bytes = self.last.is_some()
            && (real || self.reader == Reader::Attachment)
            && self.bytes + record.bytes > self.limit;
        if exceeds_bytes || frames.len() + usize::from(missing) >= MAX_PAGE_FRAMES {
            let (index, _) = self.last.context("too many gaps for one transcript page")?;
            frames.truncate(index + 1);
            self.output.has_more = true;
            return Ok(false);
        }
        if real {
            if missing {
                frames.push(missing_before(&record.frame, self.output.next_sequence));
            }
            self.last = Some((frames.len(), record.end));
            if self.reader == Reader::Raw {
                self.output.next_epoch = Some(record.frame.epoch.clone());
            }
            self.output.next_sequence = record.frame.sequence;
        }
        self.bytes += record.bytes;
        frames.push(record.frame);
        Ok(true)
    }
}

struct Selection {
    page: Page,
    start: Option<u64>,
    prefix: WatchPrefix,
    preceding: Vec<Record>,
}

fn read_page(
    root: &Path,
    session_id: &str,
    epoch: Option<&str>,
    after: u64,
    limit: usize,
    reader: Reader,
    mut attachment: Option<AttachmentRead<'_>>,
) -> Result<(TranscriptPage, WatchPrefix, Option<AttachmentStamp>)> {
    if matches!(reader, Reader::History | Reader::Watch) {
        uuid::Uuid::parse_str(epoch.context("missing history epoch")?)
            .context("history epoch must be a UUID")?;
    }
    let limit = limit.clamp(1024, MAX_HISTORY_PAGE_BYTES);
    let path = transcript_path(root, session_id)?;
    let coordinator = session_coordinator(&path)?;
    let completed = attachment
        .as_ref()
        .is_some_and(|read| read.completed.is_some());
    let live_attachment = reader == Reader::Attachment && !completed;
    let stamp =
        |snapshot: &Snapshot| live_attachment.then(|| AttachmentStamp::new(&coordinator, snapshot));
    let mut state = coordinator
        .lock()
        .map_err(|_| anyhow::anyhow!("transcript session lock poisoned"))?;
    let mut warm = attachment
        .as_ref()
        .filter(|_| state.active_writer.strong_count() == 0)
        .and_then(|read| read.resume(&path, after, limit));
    let active = state.snapshot().filter(|s| Some(s.epoch.as_str()) == epoch);
    let cursor = active
        .as_ref()
        .and_then(|s| state.checkpoint(reader, after, s));
    if let (Some(snapshot), Some(cursor)) = (&active, cursor) {
        let idle_gap = reader == Reader::Watch && cursor.trailing_gap;
        if after == snapshot.sequence && (cursor.offset == snapshot.file.len || idle_gap) {
            let mut prefix = cursor.prefix.clone().unwrap_or_default();
            if idle_gap {
                // Project the known trailing loss only for this idle reply.
                // A later append resumes before the gap and consumes it.
                prefix.lose_boundary();
            }
            state.remember(reader, cursor);
            let page = Page::new(reader, epoch, after, limit);
            if let Some(read) = &mut attachment {
                read.observe(&state, snapshot.sequence, after, &page, None)?;
            }
            return Ok((page.output, prefix, stamp(snapshot)));
        }
        match read_suffix(
            &path,
            &snapshot.epoch,
            snapshot.sequence,
            snapshot.file,
            cursor,
            reader,
            limit,
        ) {
            Ok(page) if state.snapshot().as_ref() == Some(snapshot) => warm = Some(page),
            _ => state.invalidate(),
        }
    }
    let (mut selection, snapshot, physical_tip) = if let Some(selection) = warm {
        let tip = active.as_ref().map(|snapshot| snapshot.sequence);
        (selection, active, tip)
    } else {
        let mut stored = recover_selection(&path, &mut state, attachment.is_some())?;
        if matches!(reader, Reader::Raw | Reader::Attachment)
            && path.metadata()?.len() > MAX_TRANSCRIPT_BYTES
        {
            let compacted = compacted_transcript(&path)?;
            rewrite_and_sync_active(&path, &compacted, &mut state)?;
            stored = recover_selection(&path, &mut state, attachment.is_some())?;
        }
        let mut physical_tip = None;
        if let Some(read) = &mut attachment {
            let last = stored
                .iter()
                .rev()
                .find(|r| !r.frame.gap && Some(r.frame.epoch.as_str()) == epoch);
            let tip = last.map_or(0, |r| r.frame.sequence);
            let verify_end = completed || state.active_writer.strong_count() == 0;
            if verify_end && after > tip {
                bail!(INCOMPLETE_OUTPUT)
            }
            if verify_end && last.is_none() {
                if stored.iter().any(|r| r.frame.gap) {
                    bail!(INCOMPLETE_OUTPUT)
                }
                let page = Page::new(reader, epoch, after, limit);
                read.observe(&state, 0, after, &page, None)?;
                return Ok((page.output, WatchPrefix::default(), None));
            }
            physical_tip = Some(tip);
        }
        let snapshot = state.snapshot();
        let matching = snapshot
            .as_ref()
            .filter(|s| Some(s.epoch.as_str()) == epoch);
        let mut selection = full_page(stored, reader, epoch, after, limit, matching)
            .inspect_err(|_| state.invalidate())?;
        if matching.is_none() && attachment.is_none() {
            selection.start = None;
        }
        let snapshot = snapshot
            .filter(|s| selection.page.output.next_epoch.as_deref() == Some(s.epoch.as_str()));
        (selection, snapshot, physical_tip)
    };
    let gap_epoch = if reader == Reader::Attachment
        && selection.page.last.is_none()
        && !selection.page.output.frames.is_empty()
    {
        // A later watermark could skip a frame appended after this selection.
        let bound = epoch.context("missing attachment epoch")?;
        let next = selection
            .page
            .output
            .frames
            .iter()
            .filter(|gap| gap.epoch == bound)
            .map(|gap| gap.sequence)
            .chain(snapshot.as_ref().map(|s| s.sequence))
            .fold(after, u64::max);
        selection.page.output.next_sequence = next;
        Some(bound)
    } else {
        None
    };
    if let (Some(mut read), Some(tip)) = (attachment, physical_tip) {
        read.observe(&state, tip, after, &selection.page, selection.start)?;
    }
    if let Some(bound) = gap_epoch {
        for gap in &mut selection.page.output.frames {
            gap.epoch = bound.to_owned();
            gap.sequence = selection.page.output.next_sequence;
        }
    }
    let evidence = snapshot.as_ref().and_then(stamp);
    drop(state);
    let (page, prefix) = finish_selection(selection, &coordinator, snapshot, after)?;
    Ok((page, prefix, evidence))
}

fn finish_selection(
    selection: Selection,
    coordinator: &SessionCoordinator,
    snapshot: Option<Snapshot>,
    after: u64,
) -> Result<(TranscriptPage, WatchPrefix)> {
    let Selection {
        page,
        start,
        mut prefix,
        preceding,
    } = selection;
    for record in preceding {
        prefix.advance(&record.frame);
    }
    if let Some(snapshot) = snapshot {
        let reader = page.reader;
        let initial = start.map(|offset| Checkpoint {
            sequence: after,
            offset,
            prefix: (reader == Reader::Watch).then(|| prefix.clone()),
            trailing_gap: page.last.is_none() && !page.output.frames.is_empty(),
        });
        let end = page.last.and_then(|(index, offset)| {
            if page.output.next_sequence > snapshot.sequence || page.output.frames[index].gap {
                return None;
            }
            let advanced = (reader == Reader::Watch).then(|| {
                let mut advanced = prefix.clone();
                // A stale-request warning is not part of the retained prefix.
                let skip = usize::from(start.is_none() && after != 0);
                for frame in page.output.frames[..=index].iter().skip(skip) {
                    advanced.advance(frame);
                }
                advanced
            });
            Some(Checkpoint {
                sequence: page.output.next_sequence,
                offset,
                prefix: advanced,
                trailing_gap: index + 1 < page.output.frames.len(),
            })
        });
        // A writer may have appended, rotated or been replaced during decoding.
        let mut state = coordinator
            .lock()
            .map_err(|_| anyhow::anyhow!("transcript session lock poisoned"))?;
        if state.snapshot().as_ref() == Some(&snapshot) {
            for cursor in initial.into_iter().chain(end) {
                state.remember(reader, cursor);
            }
        }
    }
    Ok((page.output, prefix))
}

fn read_suffix(
    path: &Path,
    epoch: &str,
    tip: u64,
    identity: FileIdentity,
    cursor: Checkpoint,
    reader: Reader,
    limit: usize,
) -> Result<Selection> {
    use std::io::{Read, Seek, SeekFrom};

    let mut page = Page::new(reader, Some(epoch), cursor.sequence, limit);
    let mut offset = cursor.offset;
    if offset > identity.len || cursor.sequence > tip {
        bail!("transcript checkpoint is beyond the writer")
    }
    let mut file = File::open(path)?;
    if FileIdentity::check(path, &file)? != identity {
        bail!("transcript changed before seek")
    }
    if offset < identity.len {
        file.seek(SeekFrom::Start(offset))?;
        let mut input = BufReader::new(file.take(identity.len - offset));
        let mut line = Vec::new();
        while offset < identity.len {
            line.clear();
            let bytes = input.read_until(b'\n', &mut line)?;
            offset += bytes as u64;
            if line.last() != Some(&b'\n') || offset > identity.len {
                bail!("incomplete transcript suffix")
            }
            let frame: TranscriptFrame = serde_json::from_slice(&line)?;
            if frame.gap && reader == Reader::Raw {
                bail!("raw replay needs the gap cursor")
            }
            if !frame.gap
                && (frame.epoch != epoch
                    || frame.sequence <= page.output.next_sequence
                    || frame.sequence > tip)
            {
                bail!("transcript suffix lost continuity")
            }
            if !page.push(Record {
                frame,
                bytes,
                end: offset,
            })? {
                break;
            }
        }
        if FileIdentity::check(path, input.get_ref().get_ref())? != identity {
            bail!("transcript changed during seek")
        }
    }
    if !page.output.has_more && page.output.next_sequence != tip {
        bail!("transcript suffix did not reach the writer")
    }
    Ok(Selection {
        page,
        start: Some(cursor.offset),
        prefix: cursor.prefix.unwrap_or_default(),
        preceding: Vec::new(),
    })
}

fn full_page(
    stored: Vec<Record>,
    reader: Reader,
    epoch: Option<&str>,
    after: u64,
    limit: usize,
    active: Option<&Snapshot>,
) -> Result<Selection> {
    let mut page = Page::new(reader, epoch, after, limit);
    let mut records = if reader == Reader::Raw {
        stored
    } else {
        let epoch = epoch.context("missing bound epoch")?;
        if active.is_none() {
            epoch_sequence(&stored, epoch)?;
        }
        epoch_records(stored, epoch)
    };
    let found = match epoch {
        None => Some(0),
        Some(epoch) if after == 0 && reader == Reader::Raw => {
            records.iter().position(|r| r.frame.epoch == epoch)
        }
        Some(_) if after == 0 && !records.is_empty() => Some(0),
        Some(epoch) => records
            .iter()
            .position(|r| {
                r.frame.epoch == epoch
                    && r.frame.sequence == after
                    && (matches!(reader, Reader::Raw | Reader::Attachment) || !r.frame.gap)
            })
            .map(|index| index + 1),
    };
    let mut start = found.and_then(|index| {
        if after == 0 {
            let first = records.get(index)?;
            Some(first.end - first.bytes as u64)
        } else {
            let previous = records.get(index.checked_sub(1)?)?;
            (!previous.frame.gap).then_some(previous.end)
        }
    });
    let index = if let Some(index) = found {
        index
    } else if matches!(reader, Reader::History | Reader::Watch) {
        let epoch = epoch.context("missing history epoch")?;
        let later = records
            .iter()
            .position(|r| !r.frame.gap && r.frame.sequence > after);
        let message = match later {
            _ if after == 0 => "no output for this epoch is retained".to_owned(),
            Some(index) => format!(
                "output after frame {after} before frame {} of this epoch was removed by the 10 MiB retention limit",
                records[index].frame.sequence
            ),
            None => format!(
                "output after frame {after} of this epoch was removed by the 10 MiB retention limit"
            ),
        };
        page.output.frames.push(history_gap(epoch, after, message));
        later.unwrap_or(records.len())
    } else if after == 0 && active.is_some_and(|s| s.sequence == 0) {
        start = active.map(|s| s.file.len);
        records.len()
    } else {
        let gap = history_gap(
            "retention-recovery",
            0,
            "requested app transcript cursor is unavailable; replaying retained recent output"
                .into(),
        );
        page.bytes = encoded_frame(&gap)?.len();
        page.output.frames.push(gap);
        let mut bytes = page.bytes;
        let mut index = records.len();
        let mut selected_output = false;
        let skip_delivered = reader == Reader::Attachment
            && records
                .iter()
                .any(|r| !r.frame.gap && r.frame.sequence > after);
        while index > 0 {
            let candidate = &records[index - 1];
            if skip_delivered && !candidate.frame.gap && candidate.frame.sequence <= after {
                break;
            }
            if selected_output
                && (bytes + candidate.bytes > limit || records.len() - index + 1 >= MAX_PAGE_FRAMES)
            {
                break;
            }
            index -= 1;
            bytes += candidate.bytes;
            selected_output |= reader == Reader::Raw || !candidate.frame.gap;
        }
        index
    };

    let suffix = records.split_off(index);
    for record in suffix {
        if !page.push(record)? {
            break;
        }
    }
    if reader == Reader::Raw && start.is_none() && found.is_none() && page.last.is_none() {
        page.output.next_epoch = None;
        page.output.next_sequence = 0;
    }
    Ok(Selection {
        page,
        start,
        prefix: WatchPrefix::default(),
        preceding: if reader == Reader::Watch {
            records
        } else {
            Vec::new()
        },
    })
}

fn history_gap(epoch: &str, sequence: u64, data: String) -> TranscriptFrame {
    TranscriptFrame {
        epoch: epoch.to_owned(),
        sequence,
        captured_at: Utc::now().to_rfc3339(),
        encoding: "utf8".to_owned(),
        data,
        gap: true,
    }
}

fn missing_before(frame: &TranscriptFrame, previous: u64) -> TranscriptFrame {
    let sequence = frame.sequence;
    let message = if previous == 0 {
        format!("output before frame {sequence} of this epoch was removed by the 10 MiB retention limit")
    } else {
        format!("output after frame {previous} before frame {sequence} is unavailable")
    };
    history_gap(&frame.epoch, sequence.saturating_sub(1), message)
}

fn epoch_records(stored: Vec<Record>, epoch: &str) -> Vec<Record> {
    stored
        .into_iter()
        .skip_while(|r| r.frame.epoch != epoch)
        .filter(|r| r.frame.gap || r.frame.epoch == epoch)
        .collect()
}

fn retained_epoch_selection(root: &Path, session_id: &str, epoch: &str) -> Result<Vec<Record>> {
    uuid::Uuid::parse_str(epoch).context("history epoch must be a UUID")?;
    let path = transcript_path(root, session_id)?;
    let coordinator = session_coordinator(&path)?;
    let stored = {
        let mut coordination = coordinator
            .lock()
            .map_err(|_| anyhow::anyhow!("transcript session lock poisoned"))?;
        recover_incomplete_tail(&path, &mut coordination)?
    };
    let mut records = epoch_records(stored, epoch);
    if let Some(first) = records
        .first()
        .filter(|r| !r.frame.gap && r.frame.sequence > 1)
    {
        let leading = Record {
            frame: missing_before(&first.frame, 0),
            bytes: 0,
            end: first.end - first.bytes as u64,
        };
        records.insert(0, leading);
    }
    Ok(records)
}

/// Generates the one plain-text export for a session epoch from every retained
/// frame. Identical content reuses the existing file; changed content replaces
/// it by atomic rename, so a pager that already opened the prior file keeps its
/// snapshot. The path is always generated here, never supplied by a caller.
pub fn write_history_export(
    transcripts: &Path,
    artifacts: &Path,
    session_id: &str,
    epoch: &str,
) -> Result<HistoryExport> {
    let frames = retained_epoch_selection(transcripts, session_id, epoch)?
        .into_iter()
        .map(|record| record.frame)
        .collect::<Vec<_>>();
    let retained = frames
        .iter()
        .filter(|frame| !frame.gap && frame.epoch == epoch)
        .map(|frame| frame.sequence);
    let first_retained = retained.clone().min();
    let high_water_sequence = retained.max().unwrap_or(0);
    let gap_count = frames.iter().filter(|frame| frame.gap).count();
    let note = match (first_retained, gap_count) {
        (None, _) => "No output for this epoch is retained.",
        (Some(_), 0) => "All retained output for this epoch is included.",
        (Some(_), _) => {
            "Some output for this epoch was not retained; each gap is marked where it occurs."
        }
    };
    let mut text = format!(
        "AgentPane recorded output (read-only)\nSession: {session_id}\nEpoch: {epoch}\nRetained through frame: {high_water_sequence}\n{note}\n\n"
    );
    text.push_str(&recorded_history_text(&frames));
    if !text.ends_with('\n') {
        text.push('\n');
    }
    let export_hash = hex::encode(Sha256::digest(text.as_bytes()));
    let directory = history_export_directory(artifacts)?;
    let path = directory.join(format!("{session_id}-{epoch}.txt"));
    let unchanged = fs::symlink_metadata(&path)
        .ok()
        .filter(|metadata| metadata.is_file())
        .and_then(|_| fs::read(&path).ok())
        .is_some_and(|existing| existing == text.as_bytes());
    if !unchanged {
        atomic_write(&path, text.as_bytes())?;
    }
    Ok(HistoryExport {
        path,
        export_hash,
        high_water_sequence,
        retention: serde_json::json!({
            "first_retained_sequence": first_retained,
            "high_water_sequence": high_water_sequence,
            "gap_count": gap_count,
            "complete": gap_count == 0 && first_retained.is_some_and(|sequence| sequence <= 1),
        }),
        text,
    })
}

/// Resolves a generated export only when the file is still the exact bytes the
/// service bound to a history view.
pub fn validated_history_export(
    artifacts: &Path,
    session_id: &str,
    epoch: &str,
    expected_hash: &str,
) -> Result<PathBuf> {
    uuid::Uuid::parse_str(session_id).context("history session must be a UUID")?;
    uuid::Uuid::parse_str(epoch).context("history epoch must be a UUID")?;
    let path = history_export_directory(artifacts)?.join(format!("{session_id}-{epoch}.txt"));
    open_bound_history_export(&path, expected_hash)?;
    Ok(path)
}

/// Opens a generated export once, without following links, and checks the
/// bytes read through that handle against the hash bound to the view. The file
/// is returned rewound, so an atomic replacement of the path afterwards cannot
/// change what this reader shows; a replacement before the open is refused.
pub fn open_bound_history_export(path: &Path, expected_hash: &str) -> Result<File> {
    use std::io::{Read, Seek};
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("history export {} is unavailable", path.display()))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_HISTORY_EXPORT_BYTES {
        bail!("history export is not a bounded generated regular file")
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_HISTORY_EXPORT_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read history export {}", path.display()))?;
    if bytes.len() as u64 > MAX_HISTORY_EXPORT_BYTES
        || hex::encode(Sha256::digest(&bytes)) != expected_hash
    {
        bail!("history output changed after this pane was requested; reopen the pane from History in AgentPane")
    }
    file.rewind()?;
    Ok(file)
}

/// Disposable exports are reclaimed at service start. A pager from an earlier
/// boot keeps reading its open file; authoritative transcripts are untouched.
pub fn reclaim_history_exports(artifacts: &Path) -> Result<usize> {
    let directory = artifacts.join(HISTORY_EXPORT_DIRECTORY);
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error).with_context(|| format!("read {}", directory.display())),
    };
    let mut removed = 0;
    for entry in entries {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_file() || file_type.is_symlink() {
            fs::remove_file(entry.path())
                .with_context(|| format!("remove history export {}", entry.path().display()))?;
            removed += 1;
        }
    }
    Ok(removed)
}

fn history_export_directory(artifacts: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let directory = artifacts.join(HISTORY_EXPORT_DIRECTORY);
    fs::create_dir_all(&directory).with_context(|| format!("create {}", directory.display()))?;
    let metadata = fs::symlink_metadata(&directory)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        bail!("history export directory must be an owned directory, not a link")
    }
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
    Ok(directory)
}
