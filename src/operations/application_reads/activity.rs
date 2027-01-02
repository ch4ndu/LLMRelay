use super::{reference, Category, ReadRefusal};
use crate::workflow::board::VISIBLE_TASKS;
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{params, Connection, Row};
use serde::Serialize;

pub(super) const MAX_ROWS: usize = 256;

const UNKNOWN: &str = "unknown";
const PHASES: &[&str] = &[
    "ready",
    "pending",
    "planning",
    "plan_review",
    "awaiting_plan_approval",
    "awaiting_implementation_authorization",
    "implementation",
    "result_submitted",
    "code_review",
    "checks",
    "awaiting_checks",
    "final_review",
    "needs_input",
    "awaiting_human_review",
];
const ATTEMPT_STATES: &[&str] = &[
    "materialization_pending",
    "running",
    "needs_input",
    "held",
    "needs_recovery",
    "reworked",
    "done",
    "failed",
    "cancelled",
];
const ROLES: &[&str] = &[
    "manager",
    "explorer",
    "plan_reviewer",
    "implementer",
    "code_reviewer",
    "final_verifier",
    "single_agent",
    "single_agent_reviewer",
];
const SESSION_STATES: &[&str] = &[
    "launch_reserved",
    "running",
    "interrupt_requested",
    "recovery_required",
    "exited",
    "launch_failed",
];
const WORKSPACE_STATES: &[&str] = &["reserved", "ready", "recovery_required", "abandoned"];

/// The complete set of values one detail row may share.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Fact {
    TaskAttempt {
        phase: &'static str,
        status: &'static str,
        created_at: Option<String>,
    },
    ToolDecision {
        choice: &'static str,
        revision: i64,
        decided_at: Option<String>,
    },
    AgentSession {
        role: &'static str,
        phase: &'static str,
        status: &'static str,
    },
    Workspace {
        kind: &'static str,
        state: &'static str,
    },
    VerificationRun {
        outcome: &'static str,
        finished_at: Option<String>,
    },
}

impl Fact {
    fn terms(&self) -> String {
        let words = match self {
            Self::TaskAttempt { phase, status, .. } => ["task_attempt", *phase, *status, ""],
            Self::ToolDecision { choice, .. } => ["tool_decision", *choice, "", ""],
            Self::AgentSession {
                role,
                phase,
                status,
            } => ["agent_session", *role, *phase, *status],
            Self::Workspace { kind, state } => ["workspace", *kind, *state, ""],
            Self::VerificationRun { outcome, .. } => ["verification_run", *outcome, "", ""],
        };
        let words = words.join(" ");
        format!("{words} {}", words.replace('_', " "))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct DetailRow {
    pub(super) reference: String,
    task: String,
    #[serde(flatten)]
    fact: Fact,
    #[serde(skip)]
    pub(super) terms: String,
}

/// One selected category. `sources` stays private and only feeds the material revision.
#[derive(Serialize)]
pub(super) struct Details {
    pub(super) category: Category,
    sources: Vec<String>,
    pub(super) rows: Vec<DetailRow>,
}

fn known(value: Option<&str>, values: &[&'static str]) -> &'static str {
    values
        .iter()
        .find(|known| Some(**known) == value)
        .copied()
        .unwrap_or(UNKNOWN)
}

fn time(row: &Row<'_>, column: usize) -> Result<Option<String>, ReadRefusal> {
    let recorded: Option<String> = row.get(column)?;
    Ok(recorded
        .and_then(|value| DateTime::parse_from_rfc3339(&value).ok())
        .map(|time| {
            time.with_timezone(&Utc)
                .to_rfc3339_opts(SecondsFormat::Secs, true)
        }))
}

// Every query returns the source ID, task ID and material evidence before its display values.
fn query(category: Category) -> Result<(&'static str, &'static str), ReadRefusal> {
    Ok(match category {
        Category::Project | Category::Tasks => return Err(ReadRefusal::Invalid),
        Category::Attempts => (
            "attempt",
            "SELECT a.id,v.id,json_array(a.id,v.id,a.phase,a.status,a.created_at),
               a.phase,a.status,a.created_at
             FROM visible v JOIN attempts a ON a.task_id=v.id
             ORDER BY a.created_at DESC,a.id LIMIT ?2",
        ),
        Category::Decisions => (
            "decision",
            "SELECT p.id,v.id,json_array(p.id,v.id,a.id,p.revision,p.decision_kind,p.decided_at),
               p.decision_kind,p.revision,p.decided_at
             FROM visible v JOIN attempts a ON a.task_id=v.id
             JOIN permission_requests p ON p.attempt_id=a.id AND p.task_id=v.id AND p.project_id=?1
             WHERE p.decision_actor='authenticated_human' AND p.decision_kind IS NOT NULL
               AND p.decided_at IS NOT NULL
             ORDER BY p.decided_at DESC,p.id LIMIT ?2",
        ),
        Category::Activity => (
            "activity",
            "SELECT s.id,v.id,json_array(s.id,g.id,a.id,v.id,g.role,a.phase,s.status),
               g.role,a.phase,s.status
             FROM visible v JOIN attempts a ON a.task_id=v.id
             JOIN role_generations g ON g.attempt_id=a.id JOIN sessions s ON s.role_generation_id=g.id
             WHERE s.validation_cell IS NULL AND s.setup_permit_id IS NULL
             ORDER BY s.created_at DESC,s.id LIMIT ?2",
        ),
        Category::Workspaces => (
            "workspace",
            "SELECT w.id,v.id,json_array(w.id,a.id,v.id,d.generation,o.generation,w.state),
               CASE WHEN json_valid(w.policy_json)
                 THEN json_extract(w.policy_json,'$.workspace_mode') END,
               CASE WHEN json_valid(w.policy_json)
                 THEN json_extract(w.policy_json,'$.workspace_ownership') END,w.state
             FROM visible v JOIN attempts a ON a.task_id=v.id JOIN workspaces w ON w.attempt_id=a.id
             JOIN projects p ON p.id=?1 AND p.repository_identity=w.repository_identity
             LEFT JOIN delivery_workspaces d ON d.workspace_id=w.id
             LEFT JOIN task_branch_owners o ON o.workspace_id=w.id AND o.attempt_id=a.id
             ORDER BY w.created_at DESC,w.id LIMIT ?2",
        ),
        Category::Checks => (
            "check",
            "SELECT c.id,v.id,json_array(c.id,a.id,v.id,c.candidate_hash,c.selected_check_revision,
                 c.status,c.exit_code,c.finished_at),
               c.status,c.exit_code,c.finished_at
             FROM visible v JOIN attempts a ON a.task_id=v.id JOIN check_runs c ON c.attempt_id=a.id
             ORDER BY c.created_at DESC,c.id LIMIT ?2",
        ),
    })
}

fn fact(category: Category, row: &Row<'_>) -> Result<Fact, ReadRefusal> {
    let text = |column: usize| row.get::<_, Option<String>>(column);
    Ok(match category {
        Category::Project | Category::Tasks => return Err(ReadRefusal::Invalid),
        Category::Attempts => Fact::TaskAttempt {
            phase: known(text(3)?.as_deref(), PHASES),
            status: known(text(4)?.as_deref(), ATTEMPT_STATES),
            created_at: time(row, 5)?,
        },
        Category::Decisions => Fact::ToolDecision {
            choice: match text(3)?.as_deref() {
                Some("approve_once") => "allowed_once",
                Some("always_approve") => "allowed_by_rule",
                Some("deny") => "denied",
                _ => UNKNOWN,
            },
            revision: row.get(4)?,
            decided_at: time(row, 5)?,
        },
        Category::Activity => Fact::AgentSession {
            role: known(text(3)?.as_deref(), ROLES),
            phase: known(text(4)?.as_deref(), PHASES),
            status: known(text(5)?.as_deref(), SESSION_STATES),
        },
        Category::Workspaces => Fact::Workspace {
            kind: match (text(3)?.as_deref(), text(4)?.as_deref()) {
                (Some("isolated_worktree"), Some("owned_worktree")) => "separate_copy",
                (Some("main_checkout"), Some("borrowed_checkout")) => "original_folder",
                _ => UNKNOWN,
            },
            state: known(text(5)?.as_deref(), WORKSPACE_STATES),
        },
        Category::Checks => Fact::VerificationRun {
            outcome: match (text(3)?.as_deref(), row.get::<_, Option<i64>>(4)?) {
                (Some("finished"), Some(0)) => "passed",
                (Some("finished"), Some(_)) => "failed",
                (Some("launch_reserved" | "running"), _) => "unfinished",
                _ => UNKNOWN,
            },
            finished_at: time(row, 5)?,
        },
    })
}

/// Reads one bounded category from the caller's snapshot, or refuses it whole.
pub(super) fn load(
    snapshot: &Connection,
    project_id: &str,
    category: Category,
) -> Result<Details, ReadRefusal> {
    let mut details = Details {
        category,
        sources: Vec::new(),
        rows: Vec::new(),
    };
    let (kind, query) = query(category)?;
    let mut statement = snapshot.prepare(&format!("{VISIBLE_TASKS} {query}"))?;
    let mut selected = statement.query(params![project_id, (MAX_ROWS + 1) as i64])?;
    while let Some(row) = selected.next()? {
        if details.rows.len() == MAX_ROWS {
            return Err(ReadRefusal::CategoryFull(category));
        }
        let (id, task): (String, String) = (row.get(0)?, row.get(1)?);
        let fact = fact(category, row)?;
        let task_reference = reference("task", project_id, &task)?;
        details.rows.push(DetailRow {
            reference: reference(kind, project_id, &serde_json::to_string(&(&task, &id))?)?,
            terms: format!("{task_reference} {}", fact.terms()),
            task: task_reference,
            fact,
        });
        details.sources.push(row.get(2)?);
    }
    Ok(details)
}
