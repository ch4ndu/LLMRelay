//! Build one complete patch in memory. Only the Mac client chooses a destination.
use super::{Change, Content};
use anyhow::Result;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fmt::Write, path::Path};

// Reserve room for base64 and the JSON envelope in the 16 MiB desktop reply.
const PATCH_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Patch {
    text: String,
    unsupported: Vec<Value>,
    unsupported_bytes: usize,
    count: usize,
}

impl Patch {
    pub(super) fn push(&mut self, change: &Change<'_>, artifacts: &Path, id: &str) -> Result<()> {
        if self.unsupported_bytes > PATCH_LIMIT {
            return Ok(());
        }
        // Setup is a presentation group. Integration checks every Git difference.
        let reason = if !safe_path(change.path) {
            "unsafe_path"
        } else if [change.before_mode, change.after_mode].contains(&Some(0o120000)) {
            "link"
        } else if change.before_mode.unwrap_or(0o100644) != change.after_mode.unwrap_or(0o100644) {
            "permissions"
        } else {
            match change.content(artifacts, id)? {
                Content::Binary => "binary",
                Content::TooLarge => "too_large",
                Content::Text { before, after } => {
                    if self.unsupported.is_empty() && self.text.len() <= PATCH_LIMIT {
                        append(&mut self.text, change, &before, &after)?;
                    }
                    self.count += 1;
                    return Ok(());
                }
            }
        };
        let detail = json!({"path":change.path, "reason":reason});
        self.unsupported_bytes += serde_json::to_vec(&detail)?.len() + 1;
        if self.unsupported_bytes > PATCH_LIMIT {
            // A partial list could imply the rest of the result was supported.
            self.unsupported.clear();
        } else {
            self.unsupported.push(detail);
        }
        Ok(())
    }
    pub(super) fn finish(self, response: &mut Value) {
        let Self {
            text: patch,
            unsupported,
            unsupported_bytes,
            count,
        } = self;
        let refusal = if !unsupported.is_empty() {
            Some("unsupported_files")
        } else if patch.len() > PATCH_LIMIT || unsupported_bytes > PATCH_LIMIT {
            Some("too_large")
        } else if count == 0 {
            Some("no_changes")
        } else {
            None
        };
        if let Some(reason) = refusal {
            response["kind"] = json!("blocked");
            response["reason"] = json!(reason);
            response["files"] = Value::Array(unsupported);
        } else {
            response["kind"] = json!("patch");
            response["file_count"] = json!(count);
            response["sha256"] = json!(hex::encode(Sha256::digest(patch.as_bytes())));
            response["patch_base64"] = Value::String(STANDARD.encode(patch.as_bytes()));
        }
    }
}

pub(super) fn safe_path(path: &str) -> bool {
    !path.contains(['\\', ':'])
        && !path.chars().any(|c| c.is_control() || matches!(c,
            '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}'))
        && path.split('/').all(|part| {
            !part.is_empty()
                && !part.ends_with([' ', '.'])
                && !part.eq_ignore_ascii_case(".git")
                && !part.eq_ignore_ascii_case("git~1")
        })
}

fn append(out: &mut String, change: &Change<'_>, before: &str, after: &str) -> Result<()> {
    let path = change.path.replace('"', "\\\"");
    let mut a = format!("\"a/{path}\"");
    let mut b = format!("\"b/{path}\"");
    writeln!(out, "diff --git {a} {b}")?;
    if change.before_mode.is_none() {
        writeln!(out, "new file mode 100644")?;
        a = "/dev/null".into();
    } else if change.after_mode.is_none() {
        writeln!(out, "deleted file mode 100644")?;
        b = "/dev/null".into();
    }
    // Empty creations/deletions are fully represented by the mode header.
    if before == after {
        return Ok(());
    }
    writeln!(out, "--- {a}\n+++ {b}")?;
    append_hunk(out, before, after)
}

pub(crate) fn append_hunk(out: &mut String, before: &str, after: &str) -> Result<()> {
    // One hunk, retaining three context lines at either end. Byte equality and
    // LF-only splitting preserve CRLF, Unicode spelling and missing final LFs.
    let old: Vec<_> = before.split_inclusive('\n').collect();
    let new: Vec<_> = after.split_inclusive('\n').collect();
    let lead = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let tail = old[lead..]
        .iter()
        .rev()
        .zip(new[lead..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let start = lead.saturating_sub(3);
    let end = tail.saturating_sub(3);
    let range = |lines: usize| {
        let count = lines - start - end;
        let line = if count == 0 { 0 } else { start + 1 };
        format!("{line},{count}")
    };
    writeln!(out, "@@ -{} +{} @@", range(old.len()), range(new.len()))?;
    for (prefix, lines) in [
        (' ', &old[start..lead]),
        ('-', &old[lead..old.len() - tail]),
        ('+', &new[lead..new.len() - tail]),
        (' ', &new[new.len() - tail..new.len() - end]),
    ] {
        for line in lines {
            out.push(prefix);
            out.push_str(line);
            if !line.ends_with('\n') {
                out.push_str("\n\\ No newline at end of file\n");
            }
        }
    }
    Ok(())
}
