use super::{ideas, result, WORKFLOW_COMMAND_RECEIPT};
use crate::domain::{
    ChatPlanHead, ChatPlanInput, ChatPlanItem, ChatPlanLookup, ChatPlanOrigin, ChatPlanQuery,
    ChatPlanSource, ChatPlanThread, ChatTaskPin, IdeaInput, OperationResult, WorkflowCommand,
};
use crate::store::{chat_plan_extension, json_hash, Store};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::Serialize;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

mod inputs;
pub(super) use inputs::verify_save;

pub(crate) const MAX_PLAN_BYTES: usize = 64 * 1024;
const STALE: &str = "The plan changed. Refresh and review the saved version.";
const HOLD: &str =
    "The prerequisite needs an available task. Check the original draft before continuing.";

fn validate_thread(thread: &ChatPlanThread) -> Result<()> {
    ideas::identifier(&thread.project_id)?;
    ideas::identifier(&thread.chat_id)?;
    ideas::identifier(&thread.epoch)?;
    Ok(())
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn validate_head(head: &ChatPlanHead) -> Result<()> {
    ensure!(
        head.version > 0 && valid_digest(&head.digest),
        "Review the saved plan version."
    );
    Ok(())
}

pub(crate) fn validate(command: &WorkflowCommand) -> Result<()> {
    ideas::identifier(command.operation_id())?;
    validate_thread(
        command
            .chat_plan_thread()
            .context("Choose a project Chat.")?,
    )?;
    match command {
        WorkflowCommand::SaveChatPlan { thread, plan, .. } => validate_plan(thread, plan),
        WorkflowCommand::ApproveChatPlan { head, .. }
        | WorkflowCommand::CreateChatDrafts { head, .. } => validate_head(head),
        WorkflowCommand::ConvertChatIdea {
            idea_id,
            expected_version,
            project_version,
            source,
            prerequisite,
            ..
        } => {
            ideas::identifier(idea_id)?;
            ideas::identifier(&source.item_id)?;
            validate_head(&source.head)?;
            ensure!(
                *expected_version > 0 && *project_version > 0,
                "Refresh this draft."
            );
            if let Some(pin) = prerequisite {
                ensure!(
                    pin.version > 0 && !pin.task_id.trim().is_empty() && pin.task_id.len() <= 256,
                    HOLD
                );
            }
            Ok(())
        }
        _ => bail!("Choose a Chat plan action."),
    }
}

fn description(plan: &ChatPlanInput, item: &ChatPlanItem) -> String {
    let mut text = format!("{}\n\nExclusions\n{}", item.scope, item.exclusions);
    let Some(brief) = inputs::brief(plan, &item.id) else {
        return text;
    };
    let requirements: Vec<_> = item
        .request_ids
        .iter()
        .filter_map(|id| plan.requests.iter().find(|request| request.id == *id))
        .map(|request| request.text.clone())
        .collect();
    for (heading, entries) in [
        ("Requirements", &requirements),
        ("Constraints", &brief.constraints),
        ("Decisions", &brief.decisions),
        ("Open questions", &brief.open_questions),
    ] {
        text.push_str(&format!("\n\n{heading}"));
        if entries.is_empty() {
            text.push_str("\nNone");
        }
        for entry in entries {
            text.push_str(&format!("\n- {entry}"));
        }
    }
    text
}

fn proposed_version(plan: &ChatPlanInput) -> Result<i64> {
    plan.expected_head
        .as_ref()
        .map_or(0, |h| h.version)
        .checked_add(1)
        .context("Plan version exhausted.")
}

fn validate_plan(thread: &ChatPlanThread, plan: &ChatPlanInput) -> Result<()> {
    if let Some(head) = &plan.expected_head {
        validate_head(head)?;
    }
    ensure!(
        plan.project_version > 0 && valid_digest(&plan.repository_digest),
        "Refresh the project."
    );
    let size = serde_json::to_vec(&(thread, proposed_version(plan)?, plan))?.len();
    ensure!(
        plan.handoff.is_none() || size <= MAX_PLAN_BYTES,
        "This plan uses {size} of {MAX_PLAN_BYTES} bytes. Remove a change or shorten a brief."
    );
    ensure!(
        (1..=32).contains(&plan.requests.len())
            && (1..=32).contains(&plan.items.len())
            && size <= MAX_PLAN_BYTES,
        "Use 1 to 32 requests and groups. Keep the plan within 64 KiB."
    );
    let mut ids = HashSet::new();
    let mut remaining = HashSet::new();
    for request in &plan.requests {
        ensure!(
            ids.insert(ideas::identifier(&request.id)?) && !request.text.trim().is_empty(),
            "Give each request a distinct ID and some text."
        );
        remaining.insert(request.id.as_str());
    }
    for item in &plan.items {
        ensure!(
            ids.insert(ideas::identifier(&item.id)?)
                && !item.request_ids.is_empty()
                && item
                    .request_ids
                    .iter()
                    .all(|id| remaining.remove(id.as_str())),
            "Use distinct groups and assign each request to one group."
        );
        ensure!(
            item.title == item.title.trim()
                && [
                    &item.rationale,
                    &item.scope,
                    &item.exclusions,
                    &item.finish_line
                ]
                .iter()
                .all(|s| !s.trim().is_empty()),
            "Complete the title, grouping reason, scope, exclusions and finish line."
        );
        let criteria = std::slice::from_ref(&item.finish_line);
        super::validate_task(&item.title, criteria)?;
        super::validate_draft_content(&description(plan, item), criteria)?;
        let mut next = item.prerequisite_id.as_ref();
        let mut visited = HashSet::from([&item.id]);
        while let Some(id) = next {
            ensure!(visited.insert(id), "Remove the cycle in the prerequisites.");
            next = plan
                .items
                .iter()
                .find(|i| i.id == *id)
                .context("Choose a prerequisite from this plan.")?
                .prerequisite_id
                .as_ref();
        }
    }
    ensure!(remaining.is_empty(), "Assign every request to a group.");
    ensure!(
        plan.items.iter().any(|item| item.selected),
        "Select at least one draft."
    );
    inputs::validate(plan)
}

pub(super) fn verified_folders(
    app: Option<&crate::operations::Application>,
    thread: &ChatPlanThread,
) -> Result<Vec<crate::chat::Folder>> {
    if let Some(app) = app {
        let open: bool = app.store.lock()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM chats WHERE project_id=?1 AND id=?2 AND epoch=?3 AND state='open')",
            params![thread.project_id, thread.chat_id, thread.epoch],
            |row| row.get(0),
        )?;
        if open {
            return app.scheduler.folders.verified(&app.store);
        }
    }
    Ok(Vec::new())
}

#[derive(Serialize)]
struct Project {
    project_version: i64,
    repository_digest: String,
    recording_available: bool,
    eligible: bool,
}

fn project(
    db: &Connection,
    thread: &ChatPlanThread,
    verified: &[crate::chat::Folder],
) -> Result<Project> {
    let mut query = db.prepare(
        "SELECT p.version,p.repository_identity,p.repository_path,c.id IS NOT NULL,
            coalesce(c.state IN ('open','closed') AND c.keyboard_requested=1
                AND c.repository_identity=p.repository_identity AND c.folder=p.repository_path,0),
            coalesce(c.state='open',0),coalesce(c.version,0)
         FROM projects p LEFT JOIN chats c ON c.project_id=p.id AND c.id=?2 AND c.epoch=?3
         WHERE p.id=?1 AND p.internal_purpose IS NULL AND p.repository_identity!=''",
    )?;
    let mut rows = query.query(params![thread.project_id, thread.chat_id, thread.epoch])?;
    let row = rows.next()?.context("Choose an available project.")?;
    let path: String = row.get(2)?;
    let version: i64 = row.get(6)?;
    let verified_open = verified.iter().any(|folder| {
        folder.id == thread.chat_id && folder.version == version && folder.path == path
    });
    Ok(Project {
        project_version: row.get(0)?,
        repository_digest: json_hash(&row.get::<_, String>(1)?)?,
        recording_available: row.get(3)?,
        eligible: row.get::<_, bool>(4)? && (!row.get::<_, bool>(5)? || verified_open),
    })
}

fn latest(db: &Connection, thread: &ChatPlanThread) -> Result<Option<ChatPlanHead>> {
    Ok(db
        .query_row(
            "SELECT version,digest FROM chat_plan_versions
         WHERE project_id=?1 AND chat_id=?2 AND epoch=?3 ORDER BY version DESC LIMIT 1",
            params![thread.project_id, thread.chat_id, thread.epoch],
            |row| {
                Ok(ChatPlanHead {
                    version: row.get(0)?,
                    digest: row.get(1)?,
                })
            },
        )
        .optional()?)
}

#[derive(Serialize)]
struct Review {
    head: ChatPlanHead,
    plan: ChatPlanInput,
    actor_key: String,
    save_id: String,
    saved_at: String,
    approval_id: Option<String>,
    approved_at: Option<String>,
    creation_id: Option<String>,
    created_at: Option<String>,
}

fn review(db: &Connection, thread: &ChatPlanThread, version: i64) -> Result<Review> {
    let mut query = db.prepare(
        "SELECT digest,plan_json,actor_key,save_id,saved_at,approval_id,approved_at,creation_id,created_at
         FROM chat_plan_versions WHERE project_id=?1 AND chat_id=?2 AND epoch=?3 AND version=?4
         AND actor_key='human_control'",
    )?;
    let mut rows = query.query(params![
        thread.project_id,
        thread.chat_id,
        thread.epoch,
        version
    ])?;
    let row = rows.next()?.context(STALE)?;
    let plan: ChatPlanInput = serde_json::from_str(&row.get::<_, String>(1)?)
        .map_err(|_| anyhow::anyhow!("The saved plan cannot be read."))?;
    let digest: String = row.get(0)?;
    ensure!(digest == json_hash(&(thread, version, &plan))?, STALE);
    Ok(Review {
        head: ChatPlanHead { version, digest },
        plan,
        actor_key: row.get(2)?,
        save_id: row.get(3)?,
        saved_at: row.get(4)?,
        approval_id: row.get(5)?,
        approved_at: row.get(6)?,
        creation_id: row.get(7)?,
        created_at: row.get(8)?,
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum DraftState {
    Unlinked,
    Editable,
    Rejected,
    Converted,
    Deleted,
    Unavailable,
}

#[derive(Clone, Serialize)]
struct Link {
    origin_version: i64,
    idea_id: String,
    idea_version: i64,
    prerequisite_id: Option<String>,
    task_id: Option<String>,
    task_version: Option<i64>,
}

struct Draft {
    state: DraftState,
    link: Link,
}

impl Draft {
    fn task(&self) -> Option<ChatTaskPin> {
        if self.state != DraftState::Converted {
            return None;
        }
        Some(ChatTaskPin {
            task_id: self.link.task_id.clone()?,
            version: self.link.task_version?,
        })
    }
}

type Links = HashMap<String, Draft>;

fn links(db: &Connection, thread: &ChatPlanThread) -> Result<Links> {
    let mut query = db.prepare(
        "SELECT l.item_id,l.origin_version,l.idea_id,i.version,l.prerequisite_id,l.task_id,t.version,
            i.snapshot_json IS NOT NULL,t.archived_at IS NULL AND t.lifecycle!='cancelled'
                AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=t.id),
            i.converted_task_id IS l.task_id COLLATE BINARY
         FROM chat_plan_links l LEFT JOIN ideas i ON i.id=l.idea_id
         LEFT JOIN tasks t ON t.id=l.task_id AND t.project_id=l.project_id
         WHERE l.project_id=?1 AND l.chat_id=?2 AND l.epoch=?3 LIMIT 33",
    )?;
    let mut rows = query.query(params![thread.project_id, thread.chat_id, thread.epoch])?;
    let mut links = Links::new();
    while let Some(row) = rows.next()? {
        ensure!(
            links.len() < 32 && row.get::<_, bool>(9)?,
            "Check the saved draft links."
        );
        let link = Link {
            origin_version: row.get(1)?,
            idea_id: row.get(2)?,
            idea_version: row.get(3)?,
            prerequisite_id: row.get(4)?,
            task_id: row.get(5)?,
            task_version: row.get(6)?,
        };
        let state = if row.get::<_, bool>(7)? {
            DraftState::Editable
        } else if link.task_id.is_none() {
            DraftState::Rejected
        } else if link.task_version.is_none() {
            DraftState::Deleted
        } else if row.get::<_, bool>(8)? {
            DraftState::Converted
        } else {
            DraftState::Unavailable
        };
        links.insert(row.get(0)?, Draft { state, link });
    }
    Ok(links)
}

fn check_revision(plan: &ChatPlanInput, previous: &ChatPlanInput, links: &Links) -> Result<()> {
    for old in &previous.items {
        let item = plan
            .items
            .iter()
            .find(|i| i.id == old.id)
            .context("Keep every published group, including skipped and rejected drafts.")?;
        ensure!(
            old.request_ids
                .iter()
                .all(|request| item.request_ids.contains(request)),
            "Keep each published request in its original group."
        );
        if let Some(draft) = links.get(&item.id) {
            ensure!(
                item.prerequisite_id == draft.link.prerequisite_id,
                "Keep the original prerequisite for a linked draft."
            );
        }
    }
    Ok(())
}

fn check_selection(plan: &ChatPlanInput, links: &Links) -> Result<()> {
    for item in plan
        .items
        .iter()
        .filter(|i| i.selected && !links.contains_key(&i.id))
    {
        if let Some(id) = &item.prerequisite_id {
            match links.get(id) {
                Some(draft) => ensure!(
                    matches!(draft.state, DraftState::Editable | DraftState::Converted),
                    HOLD
                ),
                None => ensure!(
                    plan.items.iter().any(|i| i.id == *id && i.selected),
                    "Select the prerequisite in this batch."
                ),
            }
        }
    }
    Ok(())
}

fn receipt(db: &Connection, command: &WorkflowCommand) -> Result<Option<OperationResult>> {
    let value = Store::operation_receipt_in(
        db,
        command.operation_id(),
        "human_control",
        WORKFLOW_COMMAND_RECEIPT,
        &json_hash(command)?,
    )?;
    let result = value
        .map(serde_json::from_value::<OperationResult>)
        .transpose()?;
    if let Some(saved) = &result {
        ensure!(
            saved.operation_id == command.operation_id(),
            "Check the original request."
        );
    }
    Ok(result)
}

pub(super) enum Decision {
    Applied(OperationResult),
    Alias(OperationResult),
}

fn alias(db: &Connection, command: &WorkflowCommand, id: &str) -> Result<Decision> {
    let mut original = command.clone();
    match &mut original {
        WorkflowCommand::SaveChatPlan { operation_id, .. }
        | WorkflowCommand::ApproveChatPlan { operation_id, .. }
        | WorkflowCommand::CreateChatDrafts { operation_id, .. } => *operation_id = id.to_owned(),
        _ => bail!("Choose a saved decision."),
    }
    let mut saved = receipt(db, &original)?.context("Check the original plan receipt.")?;
    saved.operation_id = command.operation_id().to_owned();
    Ok(Decision::Alias(saved))
}

fn require_current(project: &Project, version: i64, repository_digest: &str) -> Result<()> {
    ensure!(
        project.eligible,
        "Choose a verified open or closed project Chat."
    );
    ensure!(
        version == project.project_version && repository_digest == project.repository_digest,
        "The project changed. Refresh it and save a new plan version."
    );
    Ok(())
}

pub(super) fn apply(
    tx: &Transaction<'_>,
    command: &WorkflowCommand,
    verified: &[crate::chat::Folder],
    checked_inputs: Option<&inputs::Scope>,
    now: &str,
) -> Result<Decision> {
    let thread = command
        .chat_plan_thread()
        .context("Choose a project Chat.")?;
    let operation = command.operation_id();
    let current = latest(tx, thread)?;
    let mut mapping = Vec::new();
    let reviewed;
    let (state, head, plan) = match command {
        WorkflowCommand::SaveChatPlan { plan, .. } => {
            let version = proposed_version(plan)?;
            let digest = json_hash(&(thread, version, plan))?;
            if current.as_ref().is_some_and(|h| h.version >= version) {
                let prior = review(tx, thread, version)?;
                ensure!(prior.head.digest == digest, STALE);
                return alias(tx, command, &prior.save_id);
            }
            ensure!(plan.expected_head == current, STALE);
            require_current(
                &project(tx, thread, verified)?,
                plan.project_version,
                &plan.repository_digest,
            )?;
            let links = links(tx, thread)?;
            let previous = current
                .map(|head| review(tx, thread, head.version))
                .transpose()?
                .map(|saved| saved.plan);
            if let Some(previous) = &previous {
                check_revision(plan, previous, &links)?;
            }
            check_selection(plan, &links)?;
            inputs::check_briefs(plan, previous.as_ref(), &links)?;
            inputs::recheck_save(tx, thread, plan, verified, checked_inputs)?;
            tx.execute(
                "INSERT INTO chat_plan_versions(project_id,chat_id,epoch,version,digest,plan_json,save_id,saved_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    thread.project_id,
                    thread.chat_id,
                    thread.epoch,
                    version,
                    digest,
                    serde_json::to_string(plan)?,
                    operation,
                    now
                ],
            )?;
            ("saved", ChatPlanHead { version, digest }, plan)
        }
        WorkflowCommand::ApproveChatPlan { head, .. }
        | WorkflowCommand::CreateChatDrafts { head, .. } => {
            let saved = review(tx, thread, head.version)?;
            ensure!(saved.head == *head, STALE);
            let create = matches!(command, WorkflowCommand::CreateChatDrafts { .. });
            let completed = if create {
                &saved.creation_id
            } else {
                &saved.approval_id
            };
            if let Some(id) = completed {
                return alias(tx, command, id);
            }
            ensure!(current.as_ref() == Some(head), STALE);
            require_current(
                &project(tx, thread, verified)?,
                saved.plan.project_version,
                &saved.plan.repository_digest,
            )?;
            let links = links(tx, thread)?;
            check_selection(&saved.plan, &links)?;
            inputs::check_reports(tx, thread, &saved.plan)?;
            let (state, sql) = if create {
                ensure!(
                    saved.approval_id.is_some(),
                    "Approve this exact plan before creating drafts."
                );
                mapping = create_drafts(tx, thread, &saved, &links, operation, now)?;
                (
                    "created",
                    "UPDATE chat_plan_versions SET creation_id=?5,created_at=?6
                    WHERE project_id=?1 AND chat_id=?2 AND epoch=?3 AND version=?4
                    AND approval_id IS NOT NULL AND creation_id IS NULL",
                )
            } else {
                ("approved", "UPDATE chat_plan_versions SET approval_id=?5,approved_at=?6
                    WHERE project_id=?1 AND chat_id=?2 AND epoch=?3 AND version=?4 AND approval_id IS NULL")
            };
            let changed = tx.execute(
                sql,
                params![
                    thread.project_id,
                    thread.chat_id,
                    thread.epoch,
                    head.version,
                    operation,
                    now
                ],
            )?;
            ensure!(changed == 1, STALE);
            reviewed = saved.plan;
            (state, saved.head, &reviewed)
        }
        _ => bail!("Choose a Chat plan action."),
    };
    let selected: Vec<_> = plan
        .items
        .iter()
        .filter(|i| i.selected)
        .map(|i| &i.id)
        .collect();
    let mut outcome = result(
        operation,
        "chat_plan",
        thread.chat_id.clone(),
        Some(head.version),
        state,
    );
    outcome.detail = json!({
        "thread":thread, "digest":head.digest, "original_operation_id":operation,
        "selected":selected, "drafts":mapping
    });
    Ok(Decision::Applied(outcome))
}

#[derive(Serialize)]
struct CreatedDraft {
    item_id: String,
    idea_id: String,
}

fn create_drafts(
    tx: &Transaction<'_>,
    thread: &ChatPlanThread,
    saved: &Review,
    links: &Links,
    operation: &str,
    now: &str,
) -> Result<Vec<CreatedDraft>> {
    let mut mapping = Vec::new();
    let mut inputs = Vec::new();
    let mut added = Vec::new();
    for item in saved.plan.items.iter().filter(|item| item.selected) {
        let idea_id = if let Some(existing) = links.get(&item.id) {
            existing.link.idea_id.clone()
        } else {
            let id = Uuid::new_v4().to_string();
            inputs.push(IdeaInput {
                id: id.clone(),
                expected_version: 0,
                title: item.title.clone(),
                description: description(&saved.plan, item),
                acceptance_criteria: vec![item.finish_line.clone()],
                priority: 0,
                project_id: Some(thread.project_id.clone()),
                selection: None,
            });
            added.push(item);
            id
        };
        mapping.push(CreatedDraft {
            item_id: item.id.clone(),
            idea_id,
        });
    }
    if !inputs.is_empty() {
        ideas::save(tx, operation, &inputs, now)?;
        for (item, input) in added.iter().zip(&inputs) {
            tx.execute(
                "INSERT INTO chat_plan_links(project_id,chat_id,epoch,item_id,origin_version,prerequisite_id,idea_id)
                 VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![
                    thread.project_id,
                    thread.chat_id,
                    thread.epoch,
                    item.id,
                    saved.head.version,
                    item.prerequisite_id,
                    input.id
                ],
            )?;
        }
    }
    Ok(mapping)
}

#[derive(Serialize)]
struct ItemStatus {
    item_id: String,
    state: DraftState,
    link: Option<Link>,
    blocked: bool,
    prerequisite: Option<ChatTaskPin>,
}

#[derive(Serialize)]
pub struct ChatPlanStatus {
    thread: ChatPlanThread,
    project: Project,
    head: Option<ChatPlanHead>,
    review: Option<Review>,
    items: Vec<ItemStatus>,
    pub receipt: Option<OperationResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<inputs::LaterContext>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inputs: Option<inputs::InputReview>,
}

fn require_schema(db: &Connection) -> Result<()> {
    ensure!(
        chat_plan_extension(db)?,
        "Chat plans are unavailable in this workspace."
    );
    Ok(())
}

fn item_status(item: &ChatPlanItem, links: &Links) -> ItemStatus {
    let draft = links.get(&item.id);
    let state = draft.map_or(DraftState::Unlinked, |d| d.state);
    let required = draft.map_or(&item.prerequisite_id, |d| &d.link.prerequisite_id);
    let prerequisite = required
        .as_ref()
        .and_then(|id| links.get(id))
        .and_then(Draft::task);
    let blocked = required.is_some()
        && prerequisite.is_none()
        && matches!(state, DraftState::Editable | DraftState::Unlinked);
    ItemStatus {
        item_id: item.id.clone(),
        state,
        link: draft.map(|d| d.link.clone()),
        blocked,
        prerequisite,
    }
}

fn idea_source<'a>(links: &'a Links, id: &str) -> Result<&'a Draft> {
    ideas::identifier(id)?;
    links
        .values()
        .find(|d| d.link.idea_id.eq_ignore_ascii_case(id))
        .context("Choose an idea from this plan.")
}

fn operation_version(
    thread: &ChatPlanThread,
    links: &Links,
    command: &WorkflowCommand,
) -> Result<i64> {
    if let Some(scope) = command.chat_plan_thread() {
        ensure!(scope == thread, "Choose the original project Chat.");
        validate(command)?;
    } else {
        ideas::validate_request(command)?;
    }
    match command {
        WorkflowCommand::SaveChatPlan { plan, .. } => proposed_version(plan),
        WorkflowCommand::ApproveChatPlan { head, .. }
        | WorkflowCommand::CreateChatDrafts { head, .. } => Ok(head.version),
        WorkflowCommand::ConvertChatIdea { source, .. } => Ok(source.head.version),
        WorkflowCommand::DeleteIdea { idea_id, .. } => {
            Ok(idea_source(links, idea_id)?.link.origin_version)
        }
        WorkflowCommand::SaveIdeas { ideas, .. } if ideas.len() == 1 => {
            let idea = &ideas[0];
            ensure!(
                idea.project_id.as_ref() == Some(&thread.project_id) && idea.expected_version > 0,
                "Choose the original draft and project."
            );
            Ok(idea_source(links, &idea.id)?.link.origin_version)
        }
        _ => bail!("Only a saved Chat plan request can be checked here."),
    }
}

pub fn chat_plan_status(store: &Store, query: &ChatPlanQuery) -> Result<ChatPlanStatus> {
    status(store, query, &[])
}

pub(crate) fn read(
    app: &crate::operations::Application,
    query: &ChatPlanQuery,
) -> Result<ChatPlanStatus> {
    validate_thread(&query.thread)?;
    let verified = verified_folders(Some(app), &query.thread)?;
    status(&app.store, query, &verified)
}

fn status(
    store: &Store,
    query: &ChatPlanQuery,
    verified: &[crate::chat::Folder],
) -> Result<ChatPlanStatus> {
    let thread = &query.thread;
    validate_thread(thread)?;
    // Git reads finish before this function takes the store lock.
    let inputs = match &query.lookup {
        ChatPlanLookup::Inputs { request } => Some(inputs::read(store, thread, request, verified)?),
        _ => None,
    };
    let mut db = store.lock()?;
    let tx = db.transaction()?;
    require_schema(&tx)?;
    let head = latest(&tx, thread)?;
    let project = project(&tx, thread, verified)?;
    ensure!(
        head.is_some() || project.recording_available,
        "Check the original project Chat."
    );
    let links = links(&tx, thread)?;
    let mut checked = None;
    let version = match &query.lookup {
        ChatPlanLookup::Review { version } => version.or_else(|| head.as_ref().map(|h| h.version)),
        ChatPlanLookup::Idea { idea_id } => Some(idea_source(&links, idea_id)?.link.origin_version),
        ChatPlanLookup::Task { task_id } => Some(
            links
                .values()
                .find(|d| d.link.task_id.as_ref() == Some(task_id))
                .context("Choose a task from this plan.")?
                .link
                .origin_version,
        ),
        ChatPlanLookup::Operation { command } => {
            let version = operation_version(thread, &links, command)?;
            checked = receipt(&tx, command)?;
            checked.as_ref().map(|_| version)
        }
        ChatPlanLookup::Inputs { .. } => None,
    };
    let saved = version.map(|v| review(&tx, thread, v)).transpose()?;
    let context = match &saved {
        Some(saved) if checked.is_none() => inputs::later_context(&tx, thread, &saved.plan)?,
        _ => None,
    };
    let items = saved
        .iter()
        .flat_map(|r| &r.plan.items)
        .map(|item| item_status(item, &links))
        .collect();
    tx.commit()?;
    Ok(ChatPlanStatus {
        thread: thread.clone(),
        project,
        head,
        review: if checked.is_some() { None } else { saved },
        items,
        receipt: checked,
        context,
        inputs,
    })
}

pub(super) fn origins(db: &Connection) -> Result<Option<Vec<ChatPlanOrigin>>> {
    if !chat_plan_extension(db)? {
        return Ok(None);
    }
    let mut query = db.prepare(
        "SELECT l.project_id,l.chat_id,l.epoch,l.origin_version,v.digest,l.item_id,l.idea_id,l.task_id
         FROM chat_plan_links l JOIN chat_plan_versions v USING(project_id,chat_id,epoch)
         JOIN ideas i ON i.id=l.idea_id JOIN projects p ON p.id=l.project_id
         LEFT JOIN tasks t ON t.id=i.converted_task_id AND t.project_id=l.project_id
         WHERE v.version=l.origin_version AND p.internal_purpose IS NULL
           AND (i.snapshot_json IS NOT NULL OR t.id IS NOT NULL) ORDER BY l.idea_id",
    )?;
    let rows = query.query_map([], |row| {
        Ok(ChatPlanOrigin {
            source: ChatPlanSource {
                thread: ChatPlanThread {
                    project_id: row.get(0)?,
                    chat_id: row.get(1)?,
                    epoch: row.get(2)?,
                },
                head: ChatPlanHead {
                    version: row.get(3)?,
                    digest: row.get(4)?,
                },
                item_id: row.get(5)?,
            },
            idea_id: row.get(6)?,
            task_id: row.get(7)?,
        })
    })?;
    Ok(Some(rows.collect::<rusqlite::Result<_>>()?))
}

fn linked_project(db: &Connection, id: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT project_id FROM chat_plan_links WHERE idea_id=?1",
            [id],
            |row| row.get(0),
        )
        .optional()?)
}

pub(super) fn check_edit(tx: &Transaction<'_>, idea: &IdeaInput) -> Result<()> {
    if let Some(project) = linked_project(tx, &idea.id)? {
        ensure!(
            idea.project_id.as_ref() == Some(&project),
            "Keep this draft in its original project."
        );
    }
    Ok(())
}

pub(super) struct Conversion<'a> {
    source: &'a ChatPlanSource,
    prerequisite: Option<&'a ChatTaskPin>,
}

pub(super) fn check_conversion<'a>(
    tx: &Transaction<'_>,
    command: &'a WorkflowCommand,
    id: &str,
    project_id: &str,
) -> Result<Option<Conversion<'a>>> {
    let linked = linked_project(tx, id)?;
    let WorkflowCommand::ConvertChatIdea {
        source,
        prerequisite,
        project_version,
        ..
    } = command
    else {
        ensure!(
            linked.is_none(),
            "Open the original Chat plan and review this draft before converting."
        );
        return Ok(None);
    };
    let thread = &source.thread;
    ensure!(
        linked.as_deref() == Some(project_id) && thread.project_id == project_id,
        STALE
    );
    let saved = review(tx, thread, source.head.version)?;
    let current = project(tx, thread, &[])?;
    ensure!(
        saved.head == source.head
            && current.project_version == *project_version
            && current.repository_digest == saved.plan.repository_digest,
        "The source or project changed. Review the original draft."
    );
    let links = links(tx, thread)?;
    let draft = links.get(&source.item_id).context(STALE)?;
    ensure!(
        draft.state == DraftState::Editable
            && draft.link.idea_id.eq_ignore_ascii_case(id)
            && draft.link.origin_version == source.head.version,
        STALE
    );
    if let Some(required) = &draft.link.prerequisite_id {
        let pin = links.get(required).and_then(Draft::task).context(HOLD)?;
        ensure!(prerequisite.as_ref() == Some(&pin), HOLD);
    } else {
        ensure!(prerequisite.is_none(), STALE);
    }
    Ok(Some(Conversion {
        source,
        prerequisite: prerequisite.as_ref(),
    }))
}

pub(super) fn bind_task(
    tx: &Transaction<'_>,
    id: &str,
    conversion: Conversion<'_>,
    created: &mut OperationResult,
    now: &str,
) -> Result<()> {
    created.detail["source"] = json!(conversion.source);
    if let Some(pin) = conversion.prerequisite {
        let version = created.version.context("Missing draft task version.")?;
        super::require_task_editable(tx, &created.entity_id, version)?;
        super::insert_dependency(tx, &created.entity_id, &pin.task_id, now)?;
        super::bump_task(tx, &created.entity_id, version, now)?;
        created.version = Some(version + 1);
        created.detail["prerequisite"] = json!(pin);
    }
    ensure!(
        tx.execute(
            "UPDATE chat_plan_links SET task_id=?2 WHERE idea_id=?1 AND task_id IS NULL",
            params![id, created.entity_id]
        )? == 1,
        "This draft has already been used."
    );
    Ok(())
}
