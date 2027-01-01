use super::terms::{Choices, TaskKind, Terms};
use super::{check_command, preferences, queue_grant, Scope};
use crate::domain::{
    TaskAccessChecks, TaskAccessCommands, TaskAccessCompletion, TaskAccessProgression,
    TaskAccessStart, TaskDto,
};
use crate::store::Store;
use crate::workflow::{start, task_execution_retirement_problem};
use crate::workspace::{branch, reservation};
use anyhow::{bail, ensure, Result};
use rusqlite::{Connection, Transaction};
use serde_json::{json, Value};

const CHANGED: &str =
    "The task, agents, checks or workspace changed. Review the task permissions again.";

/// The person's exact displayed decision.
pub(in crate::workflow) struct Consent<'a> {
    pub(in crate::workflow) operation: &'a str,
    pub(in crate::workflow) request_hash: &'a str,
    pub(in crate::workflow) task: &'a str,
    pub(in crate::workflow) ready_version: i64,
    pub(in crate::workflow) scope_hash: &'a str,
    pub(in crate::workflow) choices: Choices,
}

impl Consent<'_> {
    pub(in crate::workflow) fn issue(
        &self,
        tx: &Transaction<'_>,
        store: &Store,
        scope: &Scope,
        now: &str,
    ) -> Result<()> {
        ensure!(
            preferences::choices(tx, self.task)? == Some(self.choices),
            CHANGED
        );
        ensure!(
            self.choices != Choices::default(),
            "These choices use the usual prompts. Choose Queue task."
        );
        if let Some(reason) = refusal(tx, self.task)? {
            bail!("{reason}")
        }
        if let Some(reason) = scope.unsupported() {
            bail!("{reason}")
        }
        let terms = Terms::review(
            tx,
            &store.compatibility_bundles,
            self.task,
            scope,
            self.choices,
        )?;
        ensure!(terms.scope_hash == self.scope_hash, CHANGED);
        queue_grant(
            tx,
            scope,
            self.task,
            self.ready_version,
            self.operation,
            &terms.scope_hash,
            now,
        )?;
        terms.save(tx, self.operation, self.request_hash)
    }
}

/// Adds the exact scope a person would authorize. It grants nothing.
pub(super) fn describe(
    db: &Connection,
    store: &Store,
    task: &TaskDto,
    projection: &mut Value,
    inspections: &mut reservation::DisplayInspections,
) -> Result<()> {
    if task.archived || task.lifecycle != "backlog" {
        return Ok(());
    }
    projection["consent"] = match preferences::choices(db, &task.id) {
        Ok(None) => return Ok(()),
        Ok(Some(choices)) => {
            let mut review = review(db, store, task, choices, inspections)?;
            review["choices"] = json!(choices);
            review
        }
        Err(error) if error.is::<rusqlite::Error>() => return Err(error),
        Err(_) => unavailable("The saved permission choices could not be read. Choose them again."),
    };
    Ok(())
}

fn unavailable(reason: &str) -> Value {
    json!({"state":"unavailable","reason":reason})
}

fn review(
    db: &Connection,
    store: &Store,
    task: &TaskDto,
    choices: Choices,
    inspections: &mut reservation::DisplayInspections,
) -> Result<Value> {
    if choices == Choices::default() {
        return Ok(json!({"state":"not_needed"}));
    }
    if let Some(reason) = refusal(db, &task.id)? {
        return Ok(unavailable(&reason));
    }
    let Ok(scope) = Scope::display(db, &task.id, task.version + 1, inspections) else {
        return Ok(unavailable(
            "The workspace could not be verified. Review workspace setup.",
        ));
    };
    if let Some(reason) = scope.unsupported() {
        return Ok(unavailable(reason));
    }
    if scope.needs_preparation(&store.compatibility_bundles) {
        return Ok(json!({
            "state":"needs_preparation",
            "reason":"Prepare the selected agents before reviewing these permissions."
        }));
    }
    let reviewed = Terms::review(db, &store.compatibility_bundles, &task.id, &scope, choices)
        .and_then(|terms| Ok((terms, starting_point(db, task)?)));
    let Ok((terms, (branch, commit))) = reviewed else {
        return Ok(unavailable(CHANGED));
    };
    Ok(json!({
        "state":"available",
        "scope_hash":terms.scope_hash,
        "task_version":task.version,
        "workspace":{
            "folder":scope.folder,
            "starting_branch":branch,
            "starting_commit":commit,
            "task_branch":branch::task_name(&task.id),
        },
        "agents":scope.agents.iter().map(|agent| json!({
            "role":agent["role"],"provider":agent["provider"],
            "model":agent["model"],"effort":agent["effort"],
        })).collect::<Vec<_>>(),
        "checks":scope.checks.iter().map(check).collect::<Result<Vec<_>>>()?,
        "terms":describe_terms(&scope, choices),
    }))
}

fn starting_point(db: &Connection, task: &TaskDto) -> Result<(String, String)> {
    let (repository, _) = reservation::starting_project(db, &task.project_id, &task.id)?;
    branch::selected(db, &task.id, &repository, None, false)
}

fn refusal(db: &Connection, task: &str) -> Result<Option<String>> {
    if start::restore_held(db)? {
        return Ok(Some(
            "Finish the database restore review before authorizing tasks.".into(),
        ));
    }
    if !reservation::ordinary(db, task)? {
        return Ok(Some(
            "Original folder needs separate permission checks. Choose Separate workspace or use the usual prompts.".into(),
        ));
    }
    let used: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_ends WHERE task_id=?1)
             OR EXISTS(SELECT 1 FROM task_workspace_plans WHERE task_id=?1 AND reserved_base IS NOT NULL)",
        [task],
        |row| row.get(0),
    )?;
    Ok(match TaskKind::read(db, task, "")? {
        TaskKind::Replacement => {
            Some("Replacement tasks use the usual prompts. Review them in Target changes.".into())
        }
        TaskKind::Ordinary if !used => task_execution_retirement_problem(db, task)?,
        _ => Some(
            "Tasks with earlier work, a schedule or selected edits use the usual prompts.".into(),
        ),
    })
}

fn check(row: &Value) -> Result<Value> {
    let arguments: Value = serde_json::from_str(row[5].as_str().unwrap_or("[]"))?;
    Ok(json!({
        "id":row[2],
        "label":row[0],
        "command":check_command(row)?,
        "executable":row[4],
        "arguments":arguments,
        "shell_command":row[6],
        "folder":row[1],
        "timeout_seconds":row[7],
    }))
}

// Queue mode and check permissions can change after this review, so those stops are conditional.
fn next_decision(single: bool, has_checks: bool, choices: Choices) -> Value {
    let approves_plan = !single && choices.progression == TaskAccessProgression::Manual;
    let accepts_locally = !single && choices.accepts_locally();
    let mut stops = Vec::new();
    if choices.start == TaskAccessStart::FollowQueue {
        stops.push("If the queue is in Manual mode, choose Start.");
    }
    if approves_plan {
        stops.push("Approve the plan.");
    } else if has_checks && choices.checks == TaskAccessChecks::Ask {
        stops.push("Approve any required check that has no current permission.");
    }
    if stops.is_empty() || (approves_plan && stops.len() == 1) {
        return if approves_plan {
            json!({"owner":"person","decision":"approve_plan"})
        } else if accepts_locally {
            json!({"owner":"service","decision":"accept_locally"})
        } else {
            json!({"owner":"person","decision":"review_result"})
        };
    }
    if !approves_plan {
        stops.push(if accepts_locally {
            "AgentPane then accepts the result on this Mac when every requirement passes."
        } else {
            "Then review the result."
        });
    }
    json!({"owner":"person","decision":stops.join(" ")})
}

fn describe_terms(scope: &Scope, choices: Choices) -> Value {
    let mut terms = json!({
        "start":match choices.start {
            TaskAccessStart::FollowQueue => {
                "Follows the project queue. In Manual mode, choose Start for this task."
            }
            TaskAccessStart::WhenEligible => {
                "Starts when eligible, even in Manual mode. Order, capacity, dependencies and holds still apply."
            }
        },
        "commands":match choices.commands {
            TaskAccessCommands::Ordinary => {
                "Agents use the usual provider prompts and your existing rules."
            }
            TaskAccessCommands::Covered => {
                "AgentPane allows eligible requests within each agent's existing restrictions. It never grants expanded access, folder trust or sign-in."
            }
        },
        "checks":match choices.checks {
            TaskAccessChecks::Ask => "You review each check that has no current permission.",
            TaskAccessChecks::Reviewed => {
                "AgentPane can run only the listed commands in the listed folders without asking again."
            }
        },
        "completion":match choices.completion {
            TaskAccessCompletion::Human => "The result waits for your review.",
            TaskAccessCompletion::Local | TaskAccessCompletion::LocalWithFullAccess => {
                "AgentPane accepts the result locally only when its reviews and required checks are current. Otherwise it waits for you."
            }
        },
        "credits":"Work, reviews and repairs can use provider credits.",
        "duration":match choices.completion {
            TaskAccessCompletion::Human => {
                "One run, with no time limit. Permission ends at review, cancellation, archive or database restore."
            }
            TaskAccessCompletion::Local | TaskAccessCompletion::LocalWithFullAccess => {
                "One run, with no time limit. Permission to work ends at review, cancellation, archive or database restore. The local decision can still finish until you pause or withdraw it."
            }
        },
        "limits":[
            "Project capacity, run limits, dependencies and review limits still apply.",
            if choices.resumes_automatically() {
                "After an interruption, the task can resume automatically if you allow it in Settings. Its permissions, workspace and agents must still match."
            } else {
                "After an interruption, the task waits for you to continue it."
            },
            "The starting branch can advance before the task starts. The task then uses its newer commit.",
            "Rework and later runs need a new decision.",
            "Pushing and merging are separate decisions."
        ],
        "stops":[
            "You can pause the task or revoke permission at any time.",
            "A changed task, agent, check or workspace needs a new review.",
            "Failed checks, missing files, denied requests and open questions wait for you."
        ],
        "next_decision":next_decision(scope.single, !scope.checks.is_empty(), choices),
    });
    if choices.resumes_automatically() {
        terms["full_access"] = json!("Full access with a separate local decision");
    }
    if !scope.single {
        terms["progression"] = json!(match choices.progression {
            TaskAccessProgression::Manual => "You approve the plan, then allow file changes.",
            TaskAccessProgression::ReviewedTrip => {
                "After an independent review approves the current plan, AgentPane approves it, then allows file changes. You can stop it between those decisions."
            }
        });
    }
    if !scope.checks.is_empty() {
        terms["check_risk"] = json!(
            "Checks run on this Mac outside the agent's sandbox. They can use the network and run scripts the agent changes."
        );
    }
    terms
}
