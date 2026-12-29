#[cfg(test)]
mod tests;

// Seeding consumes the link while the child is still Ready. Only the first
// reservation and its recovery can advance past the last proven approval.
pub(super) fn transfer_stage(
    disposition: &str,
    lifecycle: &str,
    advances: i64,
    status: Option<&str>,
    attempt: Option<&str>,
    consumed: Option<&str>,
) -> bool {
    match (disposition, lifecycle, advances, status) {
        ("held", "backlog" | "ready", 0, None) => attempt.is_none() && consumed.is_none(),
        ("held", "ready", 0, Some("workspace_reserved")) => attempt.is_some() && consumed.is_none(),
        ("consumed", "ready", 0, Some("workspace_reserved"))
        | ("consumed", "in_progress", 1, Some("workspace_reserved"))
        | ("consumed", "in_progress", 2, Some("needs_recovery")) => {
            attempt.is_some() && attempt == consumed
        }
        _ => false,
    }
}
