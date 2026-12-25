use super::protocol::{Limits, Read};
use super::Refused;
use crate::store::json_hash;
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) const FRAME: usize = 64 * 1024;

pub(super) fn settings(db: &Connection) -> Result<Limits> {
    Ok(db.query_row(
        "SELECT version,open_limit,per_chat_bytes,total_bytes FROM chat_settings WHERE singleton=1",
        [],
        |r| {
            Ok(Limits {
                expected_version: r.get(0)?,
                open_limit: r.get(1)?,
                per_chat_bytes: r.get(2)?,
                total_bytes: r.get(3)?,
            })
        },
    )?)
}

pub(super) fn usage(db: &Connection) -> Result<i64> {
    Ok(
        db.query_row("SELECT coalesce(sum(used_bytes),0) FROM chats", [], |r| {
            r.get(0)
        })?,
    )
}

fn frame_count(db: &Connection) -> Result<i64> {
    Ok(
        db.query_row("SELECT coalesce(sum(frame_count),0) FROM chats", [], |r| {
            r.get(0)
        })?,
    )
}

pub(super) fn full(db: &Connection) -> Result<bool> {
    let limits = settings(db)?;
    Ok(usage(db)? >= limits.total_bytes || frame_count(db)? >= limits.total_bytes / 4096 + 512)
}

pub(super) fn pause_full(db: &Connection) -> Result<()> {
    let limit = settings(db)?.total_bytes;
    let reason = if usage(db)? >= limit {
        "Recording paused at the storage limit. Free space or raise limits before resuming."
    } else if frame_count(db)? >= limit / 4096 + 512 {
        "Recording paused at the output fragment limit. Free space or raise limits before resuming."
    } else {
        "Recording paused because the next character would exceed the storage limit."
    };
    db.execute(
        "UPDATE chats SET paused=1,version=version+1,reason=?1 WHERE state='open' AND paused=0",
        [reason],
    )?;
    Ok(())
}

// A saved frame can become the first retained frame after rotation or trim.
fn prefix_len(data: &[u8], limit: usize) -> usize {
    let mut n = limit.min(data.len());
    while n > 0 && data.get(n).is_some_and(|&b| b & 0xc0 == 0x80) {
        n -= 1;
    }
    n
}

pub(super) fn append_text(
    tx: &Transaction<'_>,
    id: &str,
    mut offset: i64,
    text: &str,
) -> Result<()> {
    let mut remaining = text.as_bytes();
    while !remaining.is_empty() {
        let (frame, rest) = remaining.split_at(prefix_len(remaining, FRAME));
        append(tx, id, offset, frame)?;
        offset += frame.len() as i64;
        remaining = rest;
    }
    Ok(())
}

// Absolute output offsets include omissions. Only output ever enters these tables.
pub(super) fn append(tx: &Transaction<'_>, id: &str, offset: i64, data: &[u8]) -> Result<()> {
    ensure!(
        !data.is_empty() && data.len() <= FRAME,
        "Invalid chat output frame"
    );
    let limits = settings(tx)?;
    let (used,dropped,paused,count):(i64,i64,bool,i64) = tx.query_row(
        "SELECT used_bytes,dropped_bytes,paused,frame_count FROM chats WHERE id=?1 AND state!='closed'",
        [id], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    ensure!(
        used + dropped == offset,
        "Chat output changed during capture"
    );
    let last:Option<(i64,i64)> = tx.query_row(
        "SELECT offset,length(bytes) FROM chat_output WHERE chat_id=?1 ORDER BY offset DESC LIMIT 1",
        [id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    let contiguous = last.is_some_and(|(start, len)| start + len == offset);
    let free = (limits.total_bytes - usage(tx)?).max(0);
    let mut save = if paused {
        0
    } else {
        data.len().min(free as usize)
    };
    let mut removed = 0;
    let mut delta = 0_i64;
    // Bound index and row overhead even for repeated one-byte pause gaps.
    let mut merge = None;
    while save > 0 {
        merge = last.filter(|(_, n)| contiguous && n + (save as i64) <= FRAME as i64);
        if used - removed + save as i64 <= limits.per_chat_bytes
            && (merge.is_some() || count + delta < limits.per_chat_bytes / 4096 + 64)
        {
            break;
        }
        ensure!(count + delta > 1, "Cannot rotate the last recording frame.");
        removed += tx.query_row(
            "DELETE FROM chat_output WHERE chat_id=?1 AND offset=(
            SELECT min(offset) FROM chat_output WHERE chat_id=?1) RETURNING length(bytes)",
            [id],
            |r| r.get::<_, i64>(0),
        )?;
        delta -= 1;
        save = data.len().min((free + removed) as usize);
    }
    save = prefix_len(data, save);
    if save > 0 {
        if let Some((start, _)) = merge {
            tx.execute(
                "UPDATE chat_output SET bytes=CAST(bytes || ?2 AS BLOB)
                WHERE chat_id=?1 AND offset=?3",
                params![id, &data[..save], start],
            )?;
        } else if frame_count(tx)? + delta >= limits.total_bytes / 4096 + 512 {
            save = 0;
        } else {
            tx.execute(
                "INSERT INTO chat_output(chat_id,offset,bytes) VALUES(?1,?2,?3)",
                params![id, offset, &data[..save]],
            )?;
            delta += 1;
        }
    }
    let missed = (data.len() - save) as i64;
    let gap = missed > 0 && (offset == 0 || contiguous || save > 0);
    tx.execute(
        "UPDATE chats SET used_bytes=used_bytes+?2-?3,dropped_bytes=dropped_bytes+?3+?4,
        gaps=gaps+?5,frame_count=frame_count+?6 WHERE id=?1",
        params![id, save as i64, removed, missed, gap, delta],
    )?;
    if !paused && (missed > 0 || free + removed <= save as i64 || (delta > 0 && full(tx)?)) {
        pause_full(tx)?;
    }
    Ok(())
}

pub(super) fn page(request: &Read, data: &[u8], next: i64, end: i64, gap: bool) -> Value {
    json!({"chat_id":request.chat_id,"epoch":request.epoch,"cursor":request.cursor,
        "next":next,"data":STANDARD.encode(data),"more":next<end,"gap":gap})
}

pub(super) fn saved(db: &Connection, request: &Read, end: i64) -> Result<Value> {
    ensure!(
        (0..=end).contains(&request.cursor),
        "Recording cursor changed. Start reading again."
    );
    let frame:Option<(i64,Vec<u8>)>=db.query_row(
        "SELECT offset,bytes FROM chat_output WHERE chat_id=?1 AND offset>=?2 AND offset+length(bytes)>?3
         ORDER BY offset LIMIT 1",params![request.chat_id,request.cursor-FRAME as i64,request.cursor],
         |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
    let Some((start, data)) = frame else {
        return Ok(page(request, &[], end, end, request.cursor < end));
    };
    let skip = (request.cursor - start).max(0) as usize;
    let next = start + data.len() as i64;
    ensure!(
        next <= end && skip < data.len(),
        "Recording changed. Start reading again."
    );
    Ok(page(
        request,
        &data[skip..],
        next,
        end,
        start > request.cursor,
    ))
}

#[derive(Default, serde::Serialize)]
struct Loss {
    through: i64,
    bytes: i64,
    frames: i64,
}

pub(super) fn limits(
    db: &Connection,
    proposed: &Limits,
    confirmation: Option<Option<&str>>,
) -> Result<Value> {
    proposed.validate()?;
    let current = settings(db)?;
    ensure!(
        current.expected_version == proposed.expected_version,
        Refused("Chat limits changed. Refresh and review them again.")
    );
    let mut remaining = BTreeMap::new();
    let mut rows = db.prepare("SELECT id,used_bytes,recording_revision,frame_count,version,epoch FROM chats WHERE used_bytes>0 ORDER BY id")?;
    let bindings = rows
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut total = 0;
    let mut count = 0;
    let local_frames = proposed.per_chat_bytes / 4096 + 64;
    let all_frames = proposed.total_bytes / 4096 + 512;
    for (id, used, _, frames, _, _) in &bindings {
        total += used;
        count += frames;
        remaining.insert(id.clone(), (*used, *frames));
    }
    let mut losses = BTreeMap::<String, Loss>::new();
    // Remove complete oldest frames per chat first, then in global insertion order.
    for local in [true, false] {
        if local
            && remaining
                .values()
                .all(|(n, f)| *n <= proposed.per_chat_bytes && *f <= local_frames)
        {
            continue;
        }
        if !local && total <= proposed.total_bytes && count <= all_frames {
            break;
        }
        let mut frames =
            db.prepare("SELECT chat_id,offset,length(bytes) FROM chat_output ORDER BY rowid")?;
        let mut cursor = frames.query([])?;
        while let Some(row) = cursor.next()? {
            if !local && total <= proposed.total_bytes && count <= all_frames {
                break;
            }
            let id: String = row.get(0)?;
            let offset: i64 = row.get(1)?;
            let n: i64 = row.get(2)?;
            let (left, frames_left) = remaining.get_mut(&id).context("Recording totals changed")?;
            if (local && *left <= proposed.per_chat_bytes && *frames_left <= local_frames)
                || *left <= n
                || losses.get(&id).is_some_and(|l| offset < l.through)
            {
                continue;
            }
            let loss = losses.entry(id).or_default();
            loss.bytes += n;
            loss.frames += 1;
            loss.through = offset + n;
            total -= n;
            *left -= n;
            count -= 1;
            *frames_left -= 1;
        }
    }
    ensure!(
        total <= proposed.total_bytes
            && count <= all_frames
            && remaining
                .values()
                .all(|(n, f)| *n <= proposed.per_chat_bytes && *f <= local_frames),
        Refused("These limits would erase an entire recording. Choose higher limits.")
    );
    let loss = losses
        .iter()
        .map(|(id, l)| json!({"chat_id":id,"bytes":l.bytes}))
        .collect::<Vec<_>>();
    let key = if loss.is_empty() {
        None
    } else {
        let affected = bindings
            .iter()
            .filter(|(id, ..)| losses.contains_key(id))
            .collect::<Vec<_>>();
        Some(json_hash(&(proposed, affected, &losses))?)
    };
    if let Some(provided) = confirmation {
        ensure!(
            key.as_deref() == provided,
            Refused("Recording usage changed. Review the exact loss before saving.")
        );
        for (id, l) in &losses {
            let removed = db.execute(
                "DELETE FROM chat_output WHERE chat_id=?1 AND offset<?2",
                params![id, l.through],
            )?;
            ensure!(
                removed as i64 == l.frames,
                "Recording frames changed during trim."
            );
            let changed = db.execute(
                "UPDATE chats SET used_bytes=used_bytes-?2,dropped_bytes=dropped_bytes+?2,
                frame_count=frame_count-?3,version=version+1 WHERE id=?1 AND used_bytes>?2 AND frame_count>?3",
                params![id, l.bytes, l.frames],
            )?;
            ensure!(changed == 1, "Recording totals changed during trim.");
        }
        db.execute("UPDATE chat_settings SET version=version+1,open_limit=?1,per_chat_bytes=?2,total_bytes=?3
            WHERE singleton=1",params![proposed.open_limit,proposed.per_chat_bytes,proposed.total_bytes])?;
        if total == proposed.total_bytes || count == all_frames {
            pause_full(db)?;
        }
    }
    Ok(
        json!({"trim_key":key,"removed_bytes":losses.values().map(|l|l.bytes).sum::<i64>(),"loss":loss}),
    )
}
