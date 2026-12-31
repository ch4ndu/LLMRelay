//! Live files are read only for an explicit review or a new save. Later decisions use the saved bytes.
use super::{
    latest, project, proposed_version, require_current, require_schema, review, valid_digest,
    validate_head, Links, MAX_PLAN_BYTES, STALE,
};
use crate::domain::{
    ChatPlanBrief, ChatPlanCapture, ChatPlanChange, ChatPlanChangeStatus, ChatPlanContent,
    ChatPlanHandoff, ChatPlanHead, ChatPlanInput, ChatPlanInputRequest, ChatPlanReport,
    ChatPlanReportPin, ChatPlanThread, EditSource, WorkspaceEdit,
};
use crate::store::{
    task_reports::{saved_reference, SavedReference},
    Store,
};
use crate::workflow::ideas;
use crate::workspace::{
    branch,
    overlay::{self, Capture, Refused},
    reservation::ProjectInputs,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::{collections::HashSet, path::PathBuf};

const MAX_CHANGES: usize = 8;
const MAX_REPORTS: usize = 8;
const MAX_NOTES: usize = 32;
const MAX_NOTE_BYTES: usize = 2000;
const UNREADABLE: &str =
    "This version is missing, changed during the read, uses a link or cannot be read safely.";

fn attached_changes(handoff: &ChatPlanHandoff) -> impl Iterator<Item = (&str, &ChatPlanChange)> {
    handoff.briefs.iter().flat_map(|b| {
        b.changes
            .iter()
            .map(move |change| (b.item_id.as_str(), change))
    })
}

fn attached_reports(handoff: &ChatPlanHandoff) -> impl Iterator<Item = (&str, &ChatPlanReport)> {
    handoff.briefs.iter().flat_map(|b| {
        b.reports
            .iter()
            .map(move |report| (b.item_id.as_str(), report))
    })
}

fn edits(handoff: &ChatPlanHandoff) -> Vec<WorkspaceEdit> {
    attached_changes(handoff)
        .map(|(_, change)| WorkspaceEdit {
            path: change.path.clone(),
            source: change.source,
        })
        .collect()
}

pub(super) fn brief<'a>(plan: &'a ChatPlanInput, item: &str) -> Option<&'a ChatPlanBrief> {
    plan.handoff
        .as_ref()?
        .briefs
        .iter()
        .find(|brief| brief.item_id == item)
}

pub(super) fn validate(plan: &ChatPlanInput) -> Result<()> {
    let Some(handoff) = &plan.handoff else {
        return Ok(());
    };
    let source = &handoff.source;
    ensure!(
        branch::valid(&source.branch)
            && source.commit.len() == 40
            && source
                .commit
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            && source.chat_version > 0
            && source.output_end >= 0,
        "Review the source branch, commit and Chat again."
    );
    let mut items = HashSet::new();
    for brief in &handoff.briefs {
        ensure!(
            items.insert(&brief.item_id)
                && plan
                    .items
                    .iter()
                    .any(|item| item.selected && item.id == brief.item_id),
            "Write one brief for each new selected group."
        );
        for notes in [&brief.constraints, &brief.decisions, &brief.open_questions] {
            ensure!(
                notes.len() <= MAX_NOTES
                    && notes
                        .iter()
                        .all(|note| !note.trim().is_empty() && note.len() <= MAX_NOTE_BYTES),
                "Use up to 32 constraints, decisions or questions of 2,000 bytes each. Leave the list empty for none."
            );
        }
    }
    validate_edits(&edits(handoff))?;
    ensure!(
        attached_changes(handoff).all(|(_, change)| consistent(change)),
        "Review the included changes again."
    );
    validate_pins(attached_reports(handoff).map(|(_, report)| &report.pin))
}

fn validate_edits(edits: &[WorkspaceEdit]) -> Result<()> {
    ensure!(
        edits.len() <= MAX_CHANGES && overlay::valid(edits),
        "Include up to 8 changes. Use plain project-relative paths and one version of each."
    );
    Ok(())
}

fn validate_pins<'a>(pins: impl Iterator<Item = &'a ChatPlanReportPin>) -> Result<()> {
    let mut documents = HashSet::new();
    for pin in pins {
        ensure!(
            documents.insert(ideas::identifier(&pin.document_id)?)
                && documents.len() <= MAX_REPORTS
                && valid_digest(&pin.sha256)
                && [&pin.task_id, &pin.attempt_id, &pin.result_id, &pin.revision]
                    .iter()
                    .all(|id| !id.trim().is_empty() && id.len() <= 256),
            "Include up to 8 different saved report revisions with their exact references."
        );
    }
    Ok(())
}

fn consistent(change: &ChatPlanChange) -> bool {
    let valid = |content: &ChatPlanContent| {
        matches!(content.mode.as_str(), "100644" | "100755") && valid_digest(&content.sha256)
    };
    let status = match (&change.before, &change.after) {
        (None, Some(_)) => ChatPlanChangeStatus::Added,
        (Some(_), Some(_)) => ChatPlanChangeStatus::Modified,
        (Some(_), None) => ChatPlanChangeStatus::Deleted,
        (None, None) => return false,
    };
    change.status == status
        && change.before != change.after
        && change.before.iter().chain(&change.after).all(valid)
        && !change.diff.is_empty()
}

/// A linked group keeps its original brief. Every other selected group needs a new one.
pub(super) fn check_briefs(
    plan: &ChatPlanInput,
    previous: Option<&ChatPlanInput>,
    links: &Links,
) -> Result<()> {
    if plan.handoff.is_none() {
        ensure!(
            previous.is_none_or(|plan| plan.handoff.is_none()),
            "This plan has reviewed inputs. Review the inputs again before saving a revision."
        );
        return Ok(());
    }
    for item in plan.items.iter().filter(|item| item.selected) {
        ensure!(
            brief(plan, &item.id).is_some() != links.contains_key(&item.id),
            "Write a brief for each new selected group. Linked drafts keep their original brief."
        );
    }
    Ok(())
}

#[derive(PartialEq)]
pub(in crate::workflow) struct Scope {
    project_version: i64,
    repository_digest: String,
    root: PathBuf,
    identity: String,
    protected: Option<ProjectInputs>,
}

impl Scope {
    fn read(
        db: &Connection,
        thread: &ChatPlanThread,
        verified: &[crate::chat::Folder],
        version: i64,
        digest: &str,
        reads_files: bool,
    ) -> Result<Self> {
        let project = project(db, thread, verified)?;
        require_current(&project, version, digest)?;
        let (root, identity): (String, String) = db.query_row(
            "SELECT repository_path,repository_identity FROM projects WHERE id=?1",
            [&thread.project_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let protected = if reads_files {
            Some(ProjectInputs::read(db, &thread.project_id)?)
        } else {
            None
        };
        Ok(Self {
            project_version: project.project_version,
            repository_digest: project.repository_digest,
            root: root.into(),
            identity,
            protected,
        })
    }

    fn capture(&self, edits: &[WorkspaceEdit]) -> Result<Capture> {
        overlay::capture(
            &self.root,
            &self.identity,
            self.protected.as_ref(),
            edits,
            MAX_PLAN_BYTES,
        )
    }
}

fn read_store<T>(store: &Store, read: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let mut db = store.lock()?;
    let tx = db.transaction()?;
    let value = read(&tx)?;
    tx.commit()?;
    Ok(value)
}

/// Rereads the reviewed selection for a new save, before the write transaction.
pub(in crate::workflow) fn verify_save(
    store: &Store,
    thread: &ChatPlanThread,
    plan: &ChatPlanInput,
    verified: &[crate::chat::Folder],
) -> Result<Option<Scope>> {
    let Some(handoff) = &plan.handoff else {
        return Ok(None);
    };
    let version = proposed_version(plan)?;
    let edits = edits(handoff);
    let scope = read_store(store, |db| {
        let current = latest(db, thread)?;
        // The write transaction returns the original receipt or refuses a stale plan.
        if current.as_ref().is_some_and(|head| head.version >= version) {
            return Ok(None);
        }
        ensure!(plan.expected_head == current, STALE);
        Scope::read(
            db,
            thread,
            verified,
            plan.project_version,
            &plan.repository_digest,
            !edits.is_empty(),
        )
        .map(Some)
    })?;
    let Some(scope) = scope else {
        return Ok(None);
    };
    let current = scope.capture(&edits)?;
    ensure!(
        current.branch == handoff.source.branch && current.commit == handoff.source.commit,
        "The source branch or commit changed. Review the inputs again before saving."
    );
    for ((_, reviewed), change) in attached_changes(handoff).zip(current.changes) {
        let refusal = || {
            format!(
                "{} differs from the version you reviewed. Review the inputs again before saving.",
                reviewed.path
            )
        };
        ensure!(change.with_context(refusal)? == *reviewed, refusal());
    }
    Ok(Some(scope))
}

pub(super) fn recheck_save(
    db: &Connection,
    thread: &ChatPlanThread,
    plan: &ChatPlanInput,
    verified: &[crate::chat::Folder],
    checked: Option<&Scope>,
) -> Result<()> {
    let Some(handoff) = &plan.handoff else {
        return Ok(());
    };
    let current = Scope::read(
        db,
        thread,
        verified,
        plan.project_version,
        &plan.repository_digest,
        attached_changes(handoff).next().is_some(),
    )?;
    ensure!(
        checked == Some(&current),
        "The project changed while saving. Review the inputs again."
    );
    let observed = observed(db, thread)?.context("Check the original project Chat.")?;
    // Later output is newer context. A marker beyond the recording was never observed.
    ensure!(
        handoff.source.chat_version <= observed.version
            && handoff.source.output_end <= observed.output_end,
        "Review the source Chat again."
    );
    check_reports(db, thread, plan)
}

pub(super) fn check_reports(
    db: &Connection,
    thread: &ChatPlanThread,
    plan: &ChatPlanInput,
) -> Result<()> {
    for (_, report) in plan.handoff.iter().flat_map(attached_reports) {
        ensure!(
            matches!(saved_reference(db, &thread.project_id, &report.pin)?,
                SavedReference::Current(current) if *current == *report),
            "The saved report {} changed, was replaced or is unavailable. Review the inputs and save a new version.",
            report.name
        );
    }
    Ok(())
}

struct Observed {
    version: i64,
    output_end: i64,
}

fn observed(db: &Connection, thread: &ChatPlanThread) -> Result<Option<Observed>> {
    Ok(db
        .query_row(
            "SELECT version,used_bytes+dropped_bytes FROM chats
             WHERE project_id=?1 AND id=?2 AND epoch=?3",
            params![thread.project_id, thread.chat_id, thread.epoch],
            |row| {
                Ok(Observed {
                    version: row.get(0)?,
                    output_end: row.get(1)?,
                })
            },
        )
        .optional()?)
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ChangeState {
    Available,
    Unchanged,
    Changed,
    NotUnfinished,
    Excluded,
    Unreviewable,
    Unavailable,
}

#[derive(Serialize)]
struct ChangeReview {
    item_id: Option<String>,
    path: String,
    source: EditSource,
    state: ChangeState,
    reason: String,
    plan_bytes: usize,
    change: Option<ChatPlanChange>,
}

impl ChangeReview {
    fn new(
        edit: WorkspaceEdit,
        current: Result<ChatPlanChange>,
        saved: Option<(&str, &ChatPlanChange)>,
    ) -> Result<Self> {
        let (state, reason, change) = match current {
            Ok(change) => {
                // The diff header names the commit, so compare the pinned content instead.
                let state = match saved {
                    None => ChangeState::Available,
                    Some((_, old)) if old.before == change.before && old.after == change.after => {
                        ChangeState::Unchanged
                    }
                    Some(_) => ChangeState::Changed,
                };
                (state, String::new(), Some(change))
            }
            Err(error) => match error.downcast_ref::<Refused>() {
                Some(refused) => {
                    let state = match refused {
                        Refused::Protected => ChangeState::Excluded,
                        Refused::NotUnfinished => ChangeState::NotUnfinished,
                        Refused::Unreviewable => ChangeState::Unreviewable,
                    };
                    (state, refused.to_string(), None)
                }
                None => (ChangeState::Unavailable, UNREADABLE.to_owned(), None),
            },
        };
        Ok(Self {
            item_id: saved.map(|(item, _)| item.to_owned()),
            path: edit.path,
            source: edit.source,
            state,
            reason,
            plan_bytes: plan_bytes(&change)?,
            change,
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ReportState {
    Current,
    Changed,
    Superseded,
    Unavailable,
}

#[derive(Serialize)]
struct ReportReview {
    item_id: Option<String>,
    pin: ChatPlanReportPin,
    state: ReportState,
    plan_bytes: usize,
    report: Option<ChatPlanReport>,
}

impl ReportReview {
    fn read(
        db: &Connection,
        project: &str,
        item: Option<&str>,
        pin: &ChatPlanReportPin,
    ) -> Result<Self> {
        let (state, report) = match saved_reference(db, project, pin)? {
            SavedReference::Current(report) => (ReportState::Current, Some(*report)),
            SavedReference::Changed => (ReportState::Changed, None),
            SavedReference::Superseded => (ReportState::Superseded, None),
            SavedReference::Unavailable => (ReportState::Unavailable, None),
        };
        Ok(Self {
            item_id: item.map(str::to_owned),
            pin: pin.clone(),
            state,
            plan_bytes: plan_bytes(&report)?,
            report,
        })
    }
}

fn plan_bytes<T: Serialize>(input: &Option<T>) -> Result<usize> {
    match input {
        Some(input) => Ok(serde_json::to_vec(input)?.len()),
        None => Ok(0),
    }
}

#[derive(Serialize)]
struct Limits {
    plan_bytes: usize,
    changes: usize,
    reports: usize,
}

#[derive(Serialize)]
pub(super) struct InputReview {
    compared: Option<ChatPlanHead>,
    source: ChatPlanCapture,
    changes: Vec<ChangeReview>,
    reports: Vec<ReportReview>,
    limits: Limits,
}

pub(super) fn read(
    store: &Store,
    thread: &ChatPlanThread,
    request: &ChatPlanInputRequest,
    verified: &[crate::chat::Folder],
) -> Result<InputReview> {
    validate_edits(&request.changes)?;
    validate_pins(request.reports.iter())?;
    if let Some(head) = &request.compare {
        validate_head(head)?;
        ensure!(
            request.changes.is_empty() && request.reports.is_empty(),
            "Compare a saved version without choosing other inputs."
        );
    }
    let scope = |db: &Connection, reads_files| {
        Scope::read(
            db,
            thread,
            verified,
            request.project_version,
            &request.repository_digest,
            reads_files,
        )
    };
    let (before, saved, edits) =
        read_store(store, |db| {
            require_schema(db)?;
            let saved =
                match &request.compare {
                    None => None,
                    Some(head) => {
                        let saved = review(db, thread, head.version)?;
                        ensure!(saved.head == *head, STALE);
                        ensure!(
                    saved.plan.repository_digest == request.repository_digest,
                    "The project now uses another repository. This version cannot be compared."
                );
                        Some(saved.plan.handoff.context(
                            "This version contains text only. It has no inputs to compare.",
                        )?)
                    }
                };
            let edits = saved
                .as_ref()
                .map_or_else(|| request.changes.clone(), edits);
            Ok((scope(db, !edits.is_empty())?, saved, edits))
        })?;
    let reads_files = !edits.is_empty();
    let current = before.capture(&edits)?;
    let mut originals = saved.iter().flat_map(attached_changes);
    let changes = edits
        .into_iter()
        .zip(current.changes)
        .map(|(edit, change)| ChangeReview::new(edit, change, originals.next()))
        .collect::<Result<_>>()?;
    let (observed, reports) = read_store(store, |db| {
        ensure!(
            scope(db, reads_files)? == before,
            "The project changed while reading it. Review the inputs again."
        );
        let project = &thread.project_id;
        let chosen = request.reports.iter().map(|pin| (None, pin));
        let retained = saved
            .iter()
            .flat_map(attached_reports)
            .map(|(item, report)| (Some(item), &report.pin));
        let reports = chosen
            .chain(retained)
            .map(|(item, pin)| ReportReview::read(db, project, item, pin))
            .collect::<Result<_>>()?;
        let observed = observed(db, thread)?.context("Check the original project Chat.")?;
        Ok((observed, reports))
    })?;
    Ok(InputReview {
        compared: request.compare.clone(),
        source: ChatPlanCapture {
            branch: current.branch,
            commit: current.commit,
            chat_version: observed.version,
            output_end: observed.output_end,
        },
        changes,
        reports,
        limits: Limits {
            plan_bytes: MAX_PLAN_BYTES,
            changes: MAX_CHANGES,
            reports: MAX_REPORTS,
        },
    })
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum RecordingState {
    NoNewerOutput,
    NewerOutput,
    Unavailable,
}

/// What the database shows since the capture. Live files need an explicit comparison.
#[derive(Serialize)]
pub(super) struct LaterContext {
    recording: RecordingState,
    output_end: Option<i64>,
    reports: Vec<ReportReview>,
}

pub(super) fn later_context(
    db: &Connection,
    thread: &ChatPlanThread,
    plan: &ChatPlanInput,
) -> Result<Option<LaterContext>> {
    let Some(handoff) = &plan.handoff else {
        return Ok(None);
    };
    let output_end = observed(db, thread)?.map(|chat| chat.output_end);
    let recording = match output_end {
        None => RecordingState::Unavailable,
        Some(end) if end > handoff.source.output_end => RecordingState::NewerOutput,
        Some(_) => RecordingState::NoNewerOutput,
    };
    let reports = attached_reports(handoff)
        .map(|(item, report)| ReportReview::read(db, &thread.project_id, Some(item), &report.pin))
        .collect::<Result<_>>()?;
    Ok(Some(LaterContext {
        recording,
        output_end,
        reports,
    }))
}
