use anyhow::{bail, Result};
use serde_json::{json, Value};

pub const MAX_FRAME_BYTES: usize = 256 * 1024;

pub fn bounded(value: &str, limit: usize, label: &str) -> Result<()> {
    if value.trim().is_empty() || value.len() > limit || value.contains('\0') {
        bail!("Invalid {label}. Provide 1–{limit} bytes without NUL characters.")
    }
    Ok(())
}

pub(crate) fn initialize(id: &str) -> Value {
    json!({"id":id,"method":"initialize","params":{"clientInfo":{"name":"agentpane","version":crate::VERSION},"capabilities":{"experimentalApi":true}}})
}
