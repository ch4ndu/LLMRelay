use crate::config::InstancePaths;
use crate::control::{VerifiedPeer, MAX_READER_REQUEST_BYTES};
use crate::operations::Application;
use crate::service::ApplicationBinding;
use crate::store::Store;
use crate::workflow::board::VISIBLE_TASKS;
use rusqlite::{params, Connection, OptionalExtension};
use serde::de::{value::MapAccessDeserializer, DeserializeOwned, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::marker::PhantomData;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

mod activity;
use activity::{DetailRow, Details};

const PENDING_LIFETIME: Duration = Duration::from_secs(5 * 60);
const ACCESS_LIFETIME: Duration = Duration::from_secs(10 * 60);
const MAX_LIVE_REQUESTS: usize = 4;
const MAX_TASKS: usize = 512;
const MAX_SCOPE_BYTES: usize = 1024 * 1024;
const PAGE_ROWS: usize = 25;
// Leaves room for the reply envelope inside the 128 KiB frame limit.
const PAGE_BYTES: usize = 96 * 1024;
const MAX_TEXT_BYTES: usize = 512;
const MAX_SEARCH_BYTES: usize = 128;
const MAX_POINTER_BYTES: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ReadRefusal {
    #[error("This read request is not valid. Check its fields and try again.")]
    Invalid,
    #[error("Shared reads are unavailable. Use the installed AgentPane app, its bundled command and its running background service.")]
    Unavailable,
    #[error("Too many read requests are open. Close one and try again.")]
    Full,
    #[error("The service is busy. This read did not start. Try again.")]
    Busy,
    #[error("This request is waiting for a decision in AgentPane on the Mac.")]
    Pending,
    #[error("The approval does not include this information or operation.")]
    NotShared,
    #[error("That reference is not in the shared information.")]
    NotFound,
    #[error("This page is no longer valid. Start again from the first page.")]
    StaleCursor,
    #[error("The project information could not be read within the sharing limits.")]
    Unreadable,
    #[error("The {} category has more than {} entries in this project, so it cannot be shared. Start a new review without it or with just tasks.", .0.label(), activity::MAX_ROWS)]
    CategoryFull(Category),
    #[error("The selected information is over the sharing limits. Start a new review with fewer categories or just tasks.")]
    SelectionFull,
    #[error("The shared information changed. Request a new review.")]
    Changed,
    #[error("This read access ended. Start a new request.")]
    Ended,
}

impl ReadRefusal {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::Unavailable => "unavailable",
            Self::Full => "full",
            Self::Busy => "busy",
            Self::Pending => "pending",
            Self::NotShared => "not_shared",
            Self::NotFound => "not_found",
            Self::StaleCursor => "stale_cursor",
            Self::Unreadable => "unreadable",
            Self::CategoryFull(_) | Self::SelectionFull => "over_limit",
            Self::Changed => "changed",
            Self::Ended => "ended",
        }
    }

    /// A failed read keeps the grant. Only a view that no longer matches its review retires it.
    fn retires_view(self) -> bool {
        matches!(
            self,
            Self::Changed | Self::CategoryFull(_) | Self::SelectionFull
        )
    }

    pub(crate) fn ends_access(self) -> bool {
        self.retires_view() || self == Self::Ended
    }
}

impl From<rusqlite::Error> for ReadRefusal {
    fn from(_: rusqlite::Error) -> Self {
        Self::Unreadable
    }
}

impl From<serde_json::Error> for ReadRefusal {
    fn from(_: serde_json::Error) -> Self {
        Self::Unreadable
    }
}

impl From<anyhow::Error> for ReadRefusal {
    fn from(_: anyhow::Error) -> Self {
        Self::Unreadable
    }
}

/// Derived structs also accept positional arrays. Shared-read input must name every field.
pub(crate) fn named_fields<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct NamedFields<T>(PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for NamedFields<T> {
        type Value = T;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an object with named fields")
        }

        fn visit_map<A: MapAccess<'de>>(self, fields: A) -> Result<T, A::Error> {
            T::deserialize(MapAccessDeserializer::new(fields))
        }
    }

    deserializer.deserialize_map(NamedFields(PhantomData))
}

/// Decodes one bounded UTF-8 object directly, so duplicate fields are still refused.
pub(crate) fn decode_object<T: DeserializeOwned>(input: &[u8]) -> Result<T, ReadRefusal> {
    if input.len() > MAX_READER_REQUEST_BYTES {
        return Err(ReadRefusal::Invalid);
    }
    let text = std::str::from_utf8(input).map_err(|_| ReadRefusal::Invalid)?;
    let mut decoder = serde_json::Deserializer::from_str(text);
    let object = named_fields(&mut decoder).map_err(|_| ReadRefusal::Invalid)?;
    decoder.end().map_err(|_| ReadRefusal::Invalid)?;
    Ok(object)
}

/// Optional parts of a request. The project name is always shared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Access {
    pub(crate) tasks: bool,
    pub(crate) search: bool,
    pub(crate) export: bool,
}

impl Access {
    fn includes(self, other: Self) -> bool {
        (self.tasks || !other.tasks)
            && (self.search || !other.search)
            && (self.export || !other.export)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Category {
    Project,
    Tasks,
    Attempts,
    Decisions,
    Activity,
    Workspaces,
    Checks,
}

impl Category {
    /// Categories a request must name one by one, in their shared order.
    pub(crate) const DETAILS: [Self; 5] = [
        Self::Attempts,
        Self::Decisions,
        Self::Activity,
        Self::Workspaces,
        Self::Checks,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Project => "Project",
            Self::Tasks => "Tasks",
            Self::Attempts => "Task attempts",
            Self::Decisions => "Tool decisions",
            Self::Activity => "Agent sessions",
            Self::Workspaces => "Workspaces",
            Self::Checks => "Check results",
        }
    }
}

/// Everything one request or approval covers. Omitted details mean none were requested.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "SelectionFields")]
pub(crate) struct Selection {
    #[serde(flatten)]
    access: Access,
    #[serde(
        skip_serializing_if = "no_details",
        serialize_with = "serialize_details"
    )]
    details: [bool; Category::DETAILS.len()],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectionFields {
    tasks: bool,
    search: bool,
    export: bool,
    #[serde(default)]
    details: Vec<Category>,
}

impl TryFrom<SelectionFields> for Selection {
    type Error = ReadRefusal;

    fn try_from(fields: SelectionFields) -> Result<Self, ReadRefusal> {
        let access = Access {
            tasks: fields.tasks,
            search: fields.search,
            export: fields.export,
        };
        Self::new(access, &fields.details)
    }
}

impl From<Access> for Selection {
    fn from(access: Access) -> Self {
        Self {
            access,
            details: Default::default(),
        }
    }
}

impl Selection {
    /// Details describe shared tasks, so they need tasks and each may appear once.
    pub(crate) fn new(access: Access, details: &[Category]) -> Result<Self, ReadRefusal> {
        let mut selection = Self::from(access);
        for category in details {
            let position = Category::DETAILS
                .iter()
                .position(|detail| detail == category)
                .filter(|position| access.tasks && !selection.details[*position])
                .ok_or(ReadRefusal::Invalid)?;
            selection.details[position] = true;
        }
        Ok(selection)
    }

    fn details(self) -> impl Iterator<Item = Category> {
        Category::DETAILS
            .into_iter()
            .zip(self.details)
            .filter_map(|(category, selected)| selected.then_some(category))
    }

    fn shares(self, category: Category) -> bool {
        match category {
            Category::Project => true,
            Category::Tasks => self.access.tasks,
            detail => self.details().any(|selected| selected == detail),
        }
    }

    fn includes(self, other: Self) -> bool {
        self.access.includes(other.access) && other.details().all(|detail| self.shares(detail))
    }
}

fn no_details(details: &[bool; Category::DETAILS.len()]) -> bool {
    !details.contains(&true)
}

fn serialize_details<S: Serializer>(
    details: &[bool; Category::DETAILS.len()],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let selected = Category::DETAILS.iter().zip(details);
    serializer.collect_seq(selected.filter_map(|(category, selected)| selected.then_some(category)))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ReadQuery {
    List {
        category: Category,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
    },
    Detail {
        category: Category,
        reference: String,
    },
    Search {
        category: Category,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
    },
    Export {
        category: Category,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
    },
}

impl ReadQuery {
    pub(crate) fn permitted_by(&self, selection: impl Into<Selection>) -> bool {
        let selection = selection.into();
        let (category, operation) = match self {
            Self::List { category, .. } | Self::Detail { category, .. } => (category, true),
            Self::Search { category, .. } => (category, selection.access.search),
            Self::Export { category, .. } => (category, selection.access.export),
        };
        operation && selection.shares(*category)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct ProjectRow {
    reference: String,
    name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct TaskRow {
    reference: String,
    title: String,
    lifecycle: &'static str,
    priority: i64,
    depends_on: Vec<String>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(untagged)]
enum Row<'a> {
    Project(&'a ProjectRow),
    Task(&'a TaskRow),
    Detail(&'a DetailRow),
}

impl<'a> Row<'a> {
    fn reference(self) -> &'a str {
        match self {
            Self::Project(row) => &row.reference,
            Self::Task(row) => &row.reference,
            Self::Detail(row) => &row.reference,
        }
    }

    fn text(self) -> &'a str {
        match self {
            Self::Project(row) => &row.name,
            Self::Task(row) => &row.title,
            Self::Detail(row) => &row.terms,
        }
    }
}

#[derive(Serialize)]
struct Page<'a> {
    kind: &'static str,
    operation: &'static str,
    category: Category,
    revision: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<&'a ProjectRow>,
    total: usize,
    rows: Vec<Row<'a>>,
    next_cursor: Option<String>,
}

fn digest(value: &impl Serialize) -> Result<String, ReadRefusal> {
    let mut digest = Sha256::new();
    serde_json::to_writer(&mut digest, value)?;
    Ok(hex::encode(digest.finalize()))
}

fn reference(kind: &str, project: &str, id: &str) -> Result<String, ReadRefusal> {
    let digest = digest(&("application-read-reference-v1", kind, project, id))?;
    Ok(format!("{kind}-{}", &digest[..16]))
}

// Names reach terminals. Drop control and direction-changing characters.
fn display_text(raw: &str) -> String {
    let mut text = String::new();
    for ch in raw.trim().chars() {
        let ch = match ch {
            '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{feff}' => continue,
            '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' => continue,
            '\u{2028}' | '\u{2029}' => ' ',
            ch if ch.is_control() => ' ',
            ch => ch,
        };
        if text.len() + ch.len_utf8() > MAX_TEXT_BYTES {
            text.push('…');
            break;
        }
        text.push(ch);
    }
    text
}

fn known_lifecycle(value: &str) -> &'static str {
    const KNOWN: &[&str] = &[
        "backlog",
        "ready",
        "in_progress",
        "validation",
        "awaiting_review",
        "ending",
        "ended",
        "done",
        "cancelled",
    ];
    KNOWN
        .iter()
        .find(|known| **known == value)
        .copied()
        .unwrap_or("unknown")
}

struct View {
    project: ProjectRow,
    tasks: Vec<TaskRow>,
    details: Vec<Details>,
    revision: String,
}

impl View {
    fn load(
        store: &Store,
        project_id: &str,
        project_version: i64,
        selection: Selection,
    ) -> Result<Self, ReadRefusal> {
        // A tasks-only view keeps its original refusal, which does not end access.
        let overflow = if selection.details().next().is_none() {
            ReadRefusal::Unreadable
        } else {
            ReadRefusal::SelectionFull
        };
        let reader = store.independent_reader()?;
        let mut connection = reader.lock()?;
        let snapshot = connection.savepoint()?;
        let name = snapshot
            .query_row(
                "SELECT display_name FROM projects
                 WHERE id=?1 AND version=?2 AND internal_purpose IS NULL",
                params![project_id, project_version],
                |row| Ok(display_text(row.get_ref(0)?.as_str()?)),
            )
            .optional()?
            .ok_or(ReadRefusal::Changed)?;
        let project = ProjectRow {
            reference: reference("project", project_id, project_id)?,
            name,
        };
        let (sources, tasks) = if selection.access.tasks {
            task_rows(&snapshot, project_id, overflow)?
        } else {
            Default::default()
        };
        let details = selection
            .details()
            .map(|category| activity::load(&snapshot, project_id, category))
            .collect::<Result<Vec<_>, _>>()?;
        snapshot.commit()?;
        let material = serde_json::to_vec(&(
            "application-read-view-v1",
            project_id,
            project_version,
            &project,
            selection.access.tasks,
            &sources,
            &tasks,
            &details,
        ))?;
        if material.len() > MAX_SCOPE_BYTES {
            return Err(overflow);
        }
        Ok(Self {
            project,
            tasks,
            details,
            revision: hex::encode(Sha256::digest(&material)),
        })
    }

    fn rows(&self, category: Category) -> Vec<Row<'_>> {
        match category {
            Category::Project => vec![Row::Project(&self.project)],
            Category::Tasks => self.tasks.iter().map(Row::Task).collect(),
            detail => self
                .details
                .iter()
                .filter(|details| details.category == detail)
                .flat_map(|details| details.rows.iter().map(Row::Detail))
                .collect(),
        }
    }

    fn answer(&self, scope: &Scope, query: &ReadQuery) -> Result<Value, ReadRefusal> {
        if !query.permitted_by(scope.access) {
            return Err(ReadRefusal::NotShared);
        }
        let (operation, category, search, cursor) = match query {
            ReadQuery::Detail {
                category,
                reference,
            } => {
                let item = self
                    .rows(*category)
                    .into_iter()
                    .find(|row| row.reference() == reference)
                    .ok_or(ReadRefusal::NotFound)?;
                return Ok(
                    json!({"kind":"item","operation":"detail","category":category,
                    "revision":self.revision,"item":item}),
                );
            }
            ReadQuery::List { category, cursor } => ("list", *category, None, cursor),
            ReadQuery::Export { category, cursor } => ("export", *category, None, cursor),
            ReadQuery::Search {
                category,
                text,
                cursor,
            } => {
                let term = text.trim().to_lowercase();
                if term.is_empty()
                    || text.len() > MAX_SEARCH_BYTES
                    || text.chars().any(char::is_control)
                {
                    return Err(ReadRefusal::Invalid);
                }
                ("search", *category, Some(term), cursor)
            }
        };
        let rows: Vec<_> = self
            .rows(category)
            .into_iter()
            .filter(|row| {
                search
                    .as_ref()
                    .is_none_or(|term| row.text().to_lowercase().contains(term))
            })
            .collect();
        let seal = |offset: usize| -> Result<String, ReadRefusal> {
            let binding = (&scope.secret, &scope.token, &scope.revision);
            let digest = digest(&(binding, operation, category, &search, offset))?;
            Ok(format!("{offset}-{digest}"))
        };
        let start = match cursor {
            None => 0,
            Some(cursor) => {
                let offset = cursor
                    .split_once('-')
                    .filter(|_| cursor.len() <= MAX_POINTER_BYTES)
                    .and_then(|(offset, _)| offset.parse::<usize>().ok())
                    .filter(|offset| *offset < rows.len())
                    .ok_or(ReadRefusal::StaleCursor)?;
                if seal(offset)? != *cursor {
                    return Err(ReadRefusal::StaleCursor);
                }
                offset
            }
        };
        let mut page = Vec::new();
        let mut bytes = 0;
        for row in rows.iter().skip(start).take(PAGE_ROWS) {
            bytes += serde_json::to_vec(row)?.len();
            if bytes > PAGE_BYTES {
                break;
            }
            page.push(*row);
        }
        if page.is_empty() && start < rows.len() {
            return Err(ReadRefusal::Unreadable);
        }
        let next = start + page.len();
        let exporting = operation == "export";
        Ok(serde_json::to_value(Page {
            kind: "page",
            operation,
            category,
            revision: &self.revision,
            format: exporting.then_some("agentpane-application-read-v1"),
            project: (exporting && category != Category::Project).then_some(&self.project),
            total: rows.len(),
            rows: page,
            next_cursor: if next < rows.len() {
                Some(seal(next)?)
            } else {
                None
            },
        })?)
    }
}

type TaskSources = Vec<(String, i64)>;

fn task_rows(
    snapshot: &Connection,
    project_id: &str,
    overflow: ReadRefusal,
) -> Result<(TaskSources, Vec<TaskRow>), ReadRefusal> {
    let mut statement = snapshot.prepare(&format!(
        "{VISIBLE_TASKS} SELECT t.id,t.version,t.title,t.priority,t.lifecycle FROM visible t
         ORDER BY t.priority DESC,t.id LIMIT ?2"
    ))?;
    let mut selected = statement.query(params![project_id, (MAX_TASKS + 1) as i64])?;
    let mut sources = Vec::new();
    let mut tasks: Vec<TaskRow> = Vec::new();
    let mut positions = HashMap::new();
    while let Some(row) = selected.next()? {
        if tasks.len() == MAX_TASKS {
            return Err(overflow);
        }
        let id: String = row.get(0)?;
        positions.insert(id.clone(), tasks.len());
        tasks.push(TaskRow {
            reference: reference("task", project_id, &id)?,
            title: display_text(row.get_ref(2)?.as_str().map_err(anyhow::Error::from)?),
            lifecycle: known_lifecycle(row.get_ref(4)?.as_str().map_err(anyhow::Error::from)?),
            priority: row.get(3)?,
            depends_on: Vec::new(),
        });
        sources.push((id, row.get(1)?));
    }
    let mut statement = snapshot.prepare(&format!(
        "{VISIBLE_TASKS} SELECT d.task_id,d.depends_on_task_id FROM task_dependencies d
         WHERE d.task_id IN (SELECT id FROM visible)
           AND d.depends_on_task_id IN (SELECT id FROM visible)
         ORDER BY d.task_id,d.depends_on_task_id"
    ))?;
    let mut edges = statement.query([project_id])?;
    let mut bytes = 0;
    while let Some(row) = edges.next()? {
        let (task, dependency): (String, String) = (row.get(0)?, row.get(1)?);
        let (Some(&task), Some(&dependency)) = (positions.get(&task), positions.get(&dependency))
        else {
            return Err(ReadRefusal::Unreadable);
        };
        let dependency = tasks[dependency].reference.clone();
        bytes += dependency.len();
        if bytes > MAX_SCOPE_BYTES {
            return Err(overflow);
        }
        tasks[task].depends_on.push(dependency);
    }
    Ok((sources, tasks))
}

/// One reviewed selection. Approval reuses this exact value.
pub(crate) struct Scope {
    token: String,
    secret: String,
    project_id: String,
    project_version: i64,
    access: Selection,
    revision: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReadState {
    Pending,
    Allowed,
    Denied,
    Expired,
    Stopped,
    Changed,
}

impl ReadState {
    pub(crate) fn is_live(self) -> bool {
        matches!(self, Self::Pending | Self::Allowed)
    }
}

/// What a reader can learn before approval. It contains no project information.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ReaderStatus {
    pub(crate) kind: &'static str,
    pub(crate) label: String,
    pub(crate) state: ReadState,
    pub(crate) requested: Selection,
    pub(crate) allowed: Option<Selection>,
    pub(crate) seconds_left: Option<u64>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(PartialEq))]
struct ReviewedScope {
    project_id: String,
    review: String,
    revision: String,
    access: Selection,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(PartialEq))]
pub(crate) struct RequestRow {
    request: String,
    label: String,
    state: ReadState,
    requested: Selection,
    shared: Option<ReviewedScope>,
    seconds_left: Option<u64>,
}

/// Elapsed time from a fixed origin. `None` means the clock could not be read.
type ElapsedClock = Box<dyn Fn() -> Option<Duration> + Send + Sync>;

// `Instant` stops while a Mac sleeps. A decision must keep ageing.
#[cfg(target_os = "macos")]
fn platform_clock() -> ElapsedClock {
    Box::new(|| {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `time` is initialized and exclusively borrowed for this one write.
        let status = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC_RAW, &mut time) };
        if status == 0 {
            elapsed_from(time)
        } else {
            None
        }
    })
}

#[cfg(target_os = "macos")]
fn elapsed_from(time: libc::timespec) -> Option<Duration> {
    let seconds = u64::try_from(time.tv_sec).ok()?;
    let nanos = u32::try_from(time.tv_nsec).ok()?;
    (nanos < 1_000_000_000).then(|| Duration::new(seconds, nanos))
}

#[cfg(not(target_os = "macos"))]
fn platform_clock() -> ElapsedClock {
    let origin = std::time::Instant::now();
    Box::new(move || Some(origin.elapsed()))
}

enum State {
    Pending {
        until: Duration,
        review: Option<Arc<Scope>>,
    },
    Allowed {
        until: Duration,
        scope: Arc<Scope>,
    },
    Ended(ReadState),
}

struct Entry<P> {
    id: String,
    label: String,
    requested: Selection,
    peer: Arc<P>,
    state: State,
}

impl<P> Entry<P> {
    fn expire(&mut self, now: Duration) {
        if let State::Pending { until, .. } | State::Allowed { until, .. } = &self.state {
            if *until <= now {
                self.state = State::Ended(ReadState::Expired);
            }
        }
    }

    fn state(&self) -> ReadState {
        match &self.state {
            State::Pending { .. } => ReadState::Pending,
            State::Allowed { .. } => ReadState::Allowed,
            State::Ended(outcome) => *outcome,
        }
    }

    fn scope(&self) -> Option<&Arc<Scope>> {
        match &self.state {
            State::Pending { review, .. } => review.as_ref(),
            State::Allowed { scope, .. } => Some(scope),
            State::Ended(_) => None,
        }
    }

    fn seconds_left(&self, now: Duration) -> Option<u64> {
        match &self.state {
            State::Pending { until, .. } | State::Allowed { until, .. } => {
                Some(until.saturating_sub(now).as_secs())
            }
            State::Ended(_) => None,
        }
    }

    fn status(&self, now: Duration) -> ReaderStatus {
        ReaderStatus {
            kind: "status",
            label: self.label.clone(),
            state: self.state(),
            requested: self.requested,
            allowed: match &self.state {
                State::Allowed { scope, .. } => Some(scope.access),
                _ => None,
            },
            seconds_left: self.seconds_left(now),
        }
    }

    fn row(&self, now: Duration) -> RequestRow {
        self.row_with(self.seconds_left(now))
    }

    fn row_with(&self, seconds_left: Option<u64>) -> RequestRow {
        RequestRow {
            request: self.id.clone(),
            label: self.label.clone(),
            state: self.state(),
            requested: self.requested,
            shared: self.scope().map(|scope| ReviewedScope {
                project_id: scope.project_id.clone(),
                review: scope.token.clone(),
                revision: scope.revision.clone(),
                access: scope.access,
            }),
            seconds_left,
        }
    }

    fn scope_for(&self, audience: &Audience) -> Result<Arc<Scope>, ReadRefusal> {
        let scope = self.scope();
        match (audience, self.state()) {
            (_, ReadState::Changed) => Err(ReadRefusal::Changed),
            (_, state) if !state.is_live() => Err(ReadRefusal::Ended),
            (Audience::Reader, ReadState::Pending) => Err(ReadRefusal::Pending),
            (Audience::Reader, _) => scope.cloned().ok_or(ReadRefusal::Ended),
            (Audience::Mac { review }, _) => scope
                .filter(|scope| scope.token == *review)
                .cloned()
                .ok_or(ReadRefusal::Changed),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Audience {
    Reader,
    Mac { review: String },
}

/// Live requests only. Nothing here survives the reader's connection.
pub(crate) struct Registry<P> {
    clock: ElapsedClock,
    live: Mutex<Live<P>>,
}

struct Live<P> {
    entries: Vec<Entry<P>>,
    last_read: Duration,
}

impl<P> Default for Registry<P> {
    fn default() -> Self {
        Self::with_clock(platform_clock())
    }
}

/// Held by the reader's stream loop. Dropping it removes the request and any access.
pub(crate) struct ReaderGuard<P> {
    registry: Arc<Registry<P>>,
    id: String,
}

impl<P> ReaderGuard<P> {
    pub(crate) fn id(&self) -> &str {
        &self.id
    }
}

impl<P> Drop for ReaderGuard<P> {
    fn drop(&mut self) {
        self.registry
            .lock()
            .entries
            .retain(|entry| entry.id != self.id);
    }
}

/// Rechecks one result against the live decision when its first bytes leave.
pub(crate) struct Handoff<P> {
    registry: Arc<Registry<P>>,
    id: String,
    scope: Arc<Scope>,
    audience: Audience,
}

impl<P> Clone for Handoff<P> {
    fn clone(&self) -> Self {
        Self {
            registry: Arc::clone(&self.registry),
            id: self.id.clone(),
            scope: Arc::clone(&self.scope),
            audience: self.audience.clone(),
        }
    }
}

impl<P> Handoff<P> {
    /// `send` must not block. A stop or expiry waits for it or prevents it.
    pub(crate) fn publish<T>(&self, send: impl FnOnce() -> T) -> Result<T, ReadRefusal> {
        self.registry.with_entry(&self.id, |entry, _| {
            let current = entry.scope_for(&self.audience)?;
            if !Arc::ptr_eq(&current, &self.scope) {
                return Err(ReadRefusal::Changed);
            }
            Ok(send())
        })
    }

    /// Rereads the source, so call it from blocking work after any wait.
    pub(crate) fn recheck(&self, store: &Store) -> Result<(), ReadRefusal> {
        self.publish(|| ())?;
        self.registry
            .current_view(store, &self.id, &self.scope)
            .map(|_| ())
    }
}

impl<P> Registry<P> {
    pub(crate) fn with_clock(clock: ElapsedClock) -> Self {
        Self {
            clock,
            live: Mutex::new(Live {
                entries: Vec::new(),
                last_read: Duration::ZERO,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Live<P>> {
        self.live.lock().unwrap_or_else(|poisoned| {
            // An interrupted decision cannot be trusted. Drop every request before recovering.
            let mut live = poisoned.into_inner();
            live.entries.clear();
            self.live.clear_poison();
            live
        })
    }

    /// Takes the locked state, so a wait for the lock always counts as elapsed time.
    fn now(&self, live: &mut Live<P>) -> Result<Duration, ReadRefusal> {
        let now = (self.clock)()
            .filter(|now| *now >= live.last_read)
            .ok_or(ReadRefusal::Unavailable)?;
        live.last_read = now;
        Ok(now)
    }

    fn with_entry<T>(
        &self,
        id: &str,
        act: impl FnOnce(&mut Entry<P>, Duration) -> Result<T, ReadRefusal>,
    ) -> Result<T, ReadRefusal> {
        let mut live = self.lock();
        let now = self.now(&mut live)?;
        let entry = live
            .entries
            .iter_mut()
            .find(|entry| entry.id == id)
            .ok_or(ReadRefusal::Ended)?;
        entry.expire(now);
        act(entry, now)
    }

    /// Only for ending a request, which must work even when the clock cannot be read.
    fn withdraw(
        &self,
        id: &str,
        end: impl FnOnce(&mut Entry<P>) -> Result<(), ReadRefusal>,
    ) -> Result<RequestRow, ReadRefusal> {
        let mut live = self.lock();
        let now = self.now(&mut live);
        let entry = live
            .entries
            .iter_mut()
            .find(|entry| entry.id == id)
            .ok_or(ReadRefusal::Ended)?;
        if let Ok(now) = now {
            entry.expire(now);
        }
        end(entry)?;
        // An ended request has no time left, so its row needs no clock.
        Ok(entry.row_with(None))
    }

    pub(crate) fn open(
        self: &Arc<Self>,
        requested: impl Into<Selection>,
        peer: Arc<P>,
    ) -> Result<ReaderGuard<P>, ReadRefusal> {
        let requested = requested.into();
        let mut live = self.lock();
        let now = self.now(&mut live)?;
        let until = now
            .checked_add(PENDING_LIFETIME)
            .ok_or(ReadRefusal::Unavailable)?;
        let entries = &mut live.entries;
        for entry in entries.iter_mut() {
            entry.expire(now);
        }
        if entries.iter().filter(|e| e.state().is_live()).count() >= MAX_LIVE_REQUESTS {
            return Err(ReadRefusal::Full);
        }
        let label = loop {
            let random = uuid::Uuid::new_v4().simple().to_string().to_uppercase();
            let label = format!("{}-{}", &random[..4], &random[4..8]);
            if entries.iter().all(|entry| entry.label != label) {
                break label;
            }
        };
        let id = uuid::Uuid::new_v4().to_string();
        entries.push(Entry {
            id: id.clone(),
            label,
            requested,
            peer,
            state: State::Pending {
                until,
                review: None,
            },
        });
        Ok(ReaderGuard {
            registry: Arc::clone(self),
            id,
        })
    }

    pub(crate) fn status(&self, id: &str) -> Result<ReaderStatus, ReadRefusal> {
        self.with_entry(id, |entry, now| Ok(entry.status(now)))
    }

    fn list(&self) -> Result<Vec<RequestRow>, ReadRefusal> {
        let mut live = self.lock();
        let now = self.now(&mut live)?;
        let rows = live.entries.iter_mut().map(|entry| {
            entry.expire(now);
            entry.row(now)
        });
        Ok(rows.collect())
    }

    fn peer(&self, id: &str) -> Result<Arc<P>, ReadRefusal> {
        self.with_entry(id, |entry, _| Ok(Arc::clone(&entry.peer)))
    }

    /// Ends a request whose reader or source can no longer be trusted.
    pub(crate) fn end_changed(&self, id: &str) {
        let mut live = self.lock();
        for entry in live.entries.iter_mut().filter(|entry| entry.id == id) {
            if entry.state().is_live() {
                entry.state = State::Ended(ReadState::Changed);
            }
        }
    }

    fn retire(&self, id: &str, scope: &Arc<Scope>) {
        let mut live = self.lock();
        for entry in live.entries.iter_mut().filter(|entry| entry.id == id) {
            if !entry
                .scope()
                .is_some_and(|current| Arc::ptr_eq(current, scope))
            {
                continue;
            }
            match &mut entry.state {
                State::Pending { review, .. } => *review = None,
                state => *state = State::Ended(ReadState::Changed),
            }
        }
    }

    fn current_view(
        &self,
        store: &Store,
        id: &str,
        scope: &Arc<Scope>,
    ) -> Result<View, ReadRefusal> {
        let loaded = View::load(
            store,
            &scope.project_id,
            scope.project_version,
            scope.access,
        )
        .and_then(|view| {
            if view.revision == scope.revision {
                Ok(view)
            } else {
                Err(ReadRefusal::Changed)
            }
        });
        if matches!(&loaded, Err(refusal) if refusal.retires_view()) {
            self.retire(id, scope);
        }
        loaded
    }

    /// The same bounded answer for the Mac, the command and the MCP adapter.
    pub(crate) fn read(
        self: &Arc<Self>,
        store: &Store,
        id: &str,
        audience: Audience,
        query: &ReadQuery,
    ) -> Result<(Value, Handoff<P>), ReadRefusal> {
        let scope = self.with_entry(id, |entry, _| entry.scope_for(&audience))?;
        let answer = self
            .current_view(store, id, &scope)?
            .answer(&scope, query)?;
        let handoff = Handoff {
            registry: Arc::clone(self),
            id: id.to_owned(),
            scope,
            audience,
        };
        Ok((answer, handoff))
    }

    /// Prepares a review for the Mac. The reader gains nothing from it.
    pub(crate) fn propose(
        self: &Arc<Self>,
        store: &Store,
        id: &str,
        project_id: String,
        project_version: i64,
        access: impl Into<Selection>,
    ) -> Result<(Value, Handoff<P>), ReadRefusal> {
        let access = access.into();
        let require_pending = |entry: &Entry<P>| match entry.state() {
            ReadState::Pending if entry.requested.includes(access) => Ok(()),
            ReadState::Pending => Err(ReadRefusal::Invalid),
            _ => Err(ReadRefusal::Ended),
        };
        self.with_entry(id, |entry, _| require_pending(entry))?;
        let view = View::load(store, &project_id, project_version, access)?;
        let scope = Arc::new(Scope {
            token: uuid::Uuid::new_v4().to_string(),
            secret: uuid::Uuid::new_v4().to_string(),
            project_id,
            project_version,
            access,
            revision: view.revision.clone(),
        });
        let category = if access.access.tasks {
            Category::Tasks
        } else {
            Category::Project
        };
        let first = ReadQuery::List {
            category,
            cursor: None,
        };
        let page = view.answer(&scope, &first)?;
        let row = self.with_entry(id, |entry, now| {
            require_pending(entry)?;
            if let State::Pending { review, .. } = &mut entry.state {
                *review = Some(Arc::clone(&scope));
            }
            Ok(entry.row(now))
        })?;
        let handoff = Handoff {
            registry: Arc::clone(self),
            id: id.to_owned(),
            audience: Audience::Mac {
                review: scope.token.clone(),
            },
            scope,
        };
        let review = json!({"kind":"review","request":row,"project":view.project,"page":page});
        Ok((review, handoff))
    }

    fn reviewed(&self, id: &str, review: &str) -> Result<Arc<Scope>, ReadRefusal> {
        self.with_entry(id, |entry, _| {
            if entry.state() == ReadState::Allowed {
                return Err(ReadRefusal::Invalid);
            }
            entry.scope_for(&Audience::Mac {
                review: review.to_owned(),
            })
        })
    }

    /// Commits the decision for the exact review that is still current.
    pub(crate) fn allow(&self, id: &str, review: &str) -> Result<RequestRow, ReadRefusal> {
        self.with_entry(id, |entry, now| {
            if entry.state() == ReadState::Allowed {
                return Err(ReadRefusal::Invalid);
            }
            let scope = entry.scope_for(&Audience::Mac {
                review: review.to_owned(),
            })?;
            let until = now
                .checked_add(ACCESS_LIFETIME)
                .ok_or(ReadRefusal::Unavailable)?;
            entry.state = State::Allowed { until, scope };
            Ok(entry.row(now))
        })
    }

    fn deny(&self, id: &str) -> Result<RequestRow, ReadRefusal> {
        self.withdraw(id, |entry| match entry.state() {
            ReadState::Pending => {
                entry.state = State::Ended(ReadState::Denied);
                Ok(())
            }
            ReadState::Denied => Ok(()),
            _ => Err(ReadRefusal::Invalid),
        })
    }

    pub(crate) fn stop(&self, id: &str) -> Result<RequestRow, ReadRefusal> {
        self.withdraw(id, |entry| match entry.state() {
            ReadState::Allowed => {
                entry.state = State::Ended(ReadState::Stopped);
                Ok(())
            }
            ReadState::Pending => Err(ReadRefusal::Invalid),
            _ => Ok(()),
        })
    }
}

/// The service's shared-read owner, created once with `Application`.
#[derive(Default)]
pub(crate) struct ApplicationReads {
    pub(crate) requests: Arc<Registry<VerifiedPeer>>,
    installed: Mutex<Option<Arc<ApplicationBinding>>>,
}

impl ApplicationReads {
    /// Reuses the hashed installation while its file identities still match.
    pub(crate) fn installation(
        &self,
        paths: &InstancePaths,
        image: &Path,
    ) -> anyhow::Result<Arc<ApplicationBinding>> {
        let cached = self
            .installed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(binding) = cached {
            if [&binding.app, &binding.helper]
                .iter()
                .any(|file| file.path() == image)
                && binding.revalidate(paths).is_ok()
            {
                return Ok(binding);
            }
        }
        let binding = Arc::new(ApplicationBinding::establish(paths, image)?);
        *self
            .installed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&binding));
        Ok(binding)
    }
}

/// Decisions and views available only to the verified Mac app.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum AdminCommand {
    List {},
    Review {
        request: String,
        project_id: String,
        project_version: i64,
        #[serde(deserialize_with = "named_fields")]
        access: Selection,
    },
    Read {
        request: String,
        review: String,
        #[serde(deserialize_with = "named_fields")]
        query: ReadQuery,
    },
    Allow {
        request: String,
        review: String,
        revision: String,
        confirmed: bool,
    },
    Deny {
        request: String,
    },
    Stop {
        request: String,
    },
}

type AdminReply = (Value, Option<Handoff<VerifiedPeer>>);

/// Cannot fail, because the decision it reports already stands.
fn decided(row: RequestRow) -> AdminReply {
    (json!({"kind":"request","request":row}), None)
}

pub(crate) fn admin(
    app: &Application,
    actor: &VerifiedPeer,
    command: AdminCommand,
) -> Result<AdminReply, ReadRefusal> {
    let requests = &app.application_reads.requests;
    match command {
        AdminCommand::List {} => {
            let rows = requests.list()?;
            Ok((json!({"kind":"requests","requests":rows}), None))
        }
        AdminCommand::Review {
            request,
            project_id,
            project_version,
            access,
        } => {
            verify_reader(app, actor, &request)?;
            let (review, handoff) =
                requests.propose(&app.store, &request, project_id, project_version, access)?;
            Ok((review, Some(handoff)))
        }
        AdminCommand::Read {
            request,
            review,
            query,
        } => {
            verify_reader(app, actor, &request)?;
            let audience = Audience::Mac { review };
            let (answer, handoff) = requests.read(&app.store, &request, audience, &query)?;
            Ok((answer, Some(handoff)))
        }
        AdminCommand::Allow {
            request,
            review,
            revision,
            confirmed,
        } => {
            let scope = requests.reviewed(&request, &review)?;
            if !confirmed {
                return Err(ReadRefusal::Invalid);
            }
            if scope.revision != revision {
                return Err(ReadRefusal::Changed);
            }
            let reader = verify_reader(app, actor, &request)?;
            reader
                .require_unmanaged(app)
                .map_err(|_| ReadRefusal::Unavailable)?;
            requests.current_view(&app.store, &request, &scope)?;
            verify_reader(app, actor, &request)?;
            requests.allow(&request, &review).map(decided)
        }
        AdminCommand::Deny { request } => requests.deny(&request).map(decided),
        AdminCommand::Stop { request } => requests.stop(&request).map(decided),
    }
}

/// The last blocking check before a prepared Mac view may leave the service.
pub(crate) fn confirm_release(
    app: &Application,
    actor: &VerifiedPeer,
    handoff: &Handoff<VerifiedPeer>,
) -> Result<(), ReadRefusal> {
    verify_reader(app, actor, &handoff.id)?;
    handoff.recheck(&app.store)
}

fn verify_reader(
    app: &Application,
    actor: &VerifiedPeer,
    request: &str,
) -> Result<Arc<VerifiedPeer>, ReadRefusal> {
    actor
        .revalidate(&app.paths)
        .map_err(|_| ReadRefusal::Unavailable)?;
    let requests = &app.application_reads.requests;
    let reader = requests.peer(request)?;
    if reader.revalidate(&app.paths).is_err() || !reader.shares_installation(actor) {
        requests.end_changed(request);
        return Err(ReadRefusal::Changed);
    }
    Ok(reader)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    const ALL: Access = Access {
        tasks: true,
        search: true,
        export: true,
    };

    #[test]
    fn shared_view_filters_pages_and_ends_only_on_material_change() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("agentpane-reads-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let store = Store::open(&root.join("state.sqlite3"))?;
        store.lock()?.execute_batch(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
               VALUES('p','Shared','/repo','repo','base','2026-01-01','2026-01-01'),
                     ('q','Shared','/other','other','base','2026-01-01','2026-01-01');
             WITH RECURSIVE n(i) AS (SELECT 10 UNION ALL SELECT i+1 FROM n WHERE i<39)
             INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
               SELECT 't'||i,'p','Task '||i,'ready','2026-01-01','2026-01-01' FROM n;
             INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at,archived_at)
               VALUES('old','p','Task old','done','2026-01-01','2026-01-01','2026-01-02'),
                     ('foreign','q','Task 10','ready','2026-01-01','2026-01-01',NULL);
             INSERT INTO task_dependencies(task_id,depends_on_task_id,created_at)
               VALUES('t10','t11','2026-01-01'),('t10','old','2026-01-01');",
        )?;
        let requests = Arc::new(Registry::<()>::default());
        let everything = Selection::new(ALL, &Category::DETAILS)?;
        let grant = |access: Selection| -> Result<ReaderGuard<()>, ReadRefusal> {
            let guard = requests.open(everything, Arc::new(()))?;
            let (_, review) = requests.propose(&store, guard.id(), "p".into(), 1, access)?;
            requests.allow(guard.id(), &review.scope.token)?;
            Ok(guard)
        };
        let read = |guard: &ReaderGuard<()>, query: Value| -> Result<Value, ReadRefusal> {
            let query: ReadQuery = serde_json::from_value(query)?;
            requests
                .read(&store, guard.id(), Audience::Reader, &query)
                .map(|(answer, _)| answer)
        };
        let reader = grant(ALL.into())?;
        let first = read(&reader, json!({"operation":"list","category":"tasks"}))?;
        assert_eq!(first["total"], 30);
        assert_eq!(first["rows"].as_array().map(Vec::len), Some(25));
        assert_eq!(
            first["rows"][0]["depends_on"],
            json!([first["rows"][1]["reference"]])
        );
        let next = first["next_cursor"].clone();
        let last = read(
            &reader,
            json!({"operation":"list","category":"tasks","cursor":next}),
        )?;
        assert_eq!(last["rows"].as_array().map(Vec::len), Some(5));
        assert_eq!(last["next_cursor"], Value::Null);
        let moved = json!({"operation":"export","category":"tasks","cursor":next});
        assert_eq!(read(&reader, moved), Err(ReadRefusal::StaleCursor));
        let foreign = json!({"operation":"detail","category":"tasks",
            "reference":reference("task", "q", "foreign")?});
        assert_eq!(read(&reader, foreign), Err(ReadRefusal::NotFound));
        let item = &first["rows"][0];
        let detail = json!({"operation":"detail","category":"tasks","reference":item["reference"]});
        assert_eq!(read(&reader, detail)?["item"], *item);
        for (text, total) in [("task 1", 10), ("old", 0)] {
            let search = json!({"operation":"search","category":"tasks","text":text});
            assert_eq!(read(&reader, search)?["total"], total);
        }
        let export =
            |category: &str| read(&reader, json!({"operation":"export","category":category}));
        let (project, tasks) = (export("project")?, export("tasks")?);
        assert_eq!(project["rows"][0]["name"], "Shared");
        assert_eq!(project.get("project"), None);
        assert_eq!(tasks["project"], project["rows"][0]);
        assert_eq!(tasks["rows"], first["rows"]);
        for page in [&project, &tasks] {
            assert_eq!(page["format"], "agentpane-application-read-v1");
        }
        for (review, accepted) in [
            (
                json!({"kind":"review","request":"r","project_id":"p","project_version":1,"access":ALL}),
                true,
            ),
            (
                json!({"kind":"review","request":"r","project_id":"p","project_version":1,
                    "access":[true, false, false]}),
                false,
            ),
            (json!(["review", "r", "p", 1, ALL]), false),
        ] {
            assert_eq!(named_fields::<_, AdminCommand>(review).is_ok(), accepted);
        }

        let project_only = grant(
            Access {
                tasks: false,
                ..ALL
            }
            .into(),
        )?;
        let tasks = json!({"operation":"list","category":"tasks"});
        assert_eq!(
            read(&project_only, tasks.clone()),
            Err(ReadRefusal::NotShared)
        );
        store.lock()?.execute(
            "UPDATE tasks SET updated_at='2026-02-01',attention='needs_recovery' WHERE id='t10'",
            [],
        )?;
        assert_eq!(read(&reader, tasks.clone())?, first);
        store.lock()?.execute(
            "UPDATE tasks SET lifecycle='in_progress',version=version+1 WHERE id='t10'",
            [],
        )?;
        assert_eq!(read(&reader, tasks.clone()), Err(ReadRefusal::Changed));
        assert_eq!(requests.status(reader.id())?.state, ReadState::Changed);
        let project = json!({"operation":"list","category":"project"});
        assert_eq!(read(&project_only, project.clone())?["total"], 1);

        store.lock()?.execute_batch(
            r#"INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                 VALUES('a','t12','private','implementation','base',1,'running','2026-01-02T00:00:00Z','2026-01-02'),
                       ('archived','old','private','planning','base',1,'done','2026-01-02T00:00:00Z','2026-01-02');
               INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                 VALUES('g','a','implementer','claude',1,1,'running','private','2026-01-02','2026-01-02');
               INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
                 VALUES('s','g','claude','private state','{}','private','private','2026-01-02','2026-01-02');
               INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
                 VALUES('w','a','repo','/private','base','base',
                   '{"workspace_mode":"isolated_worktree","workspace_ownership":"owned_worktree"}','ready','2026-01-02','2026-01-02');
               INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,exit_code,created_at)
                 VALUES('c','a','private','private','[]','/private','finished',0,'2026-01-02');
               WITH actors(id,actor) AS (VALUES('human','authenticated_human'),('rule','human_rule'))
               INSERT INTO permission_requests(id,hook_invocation_nonce,connection_nonce,provider,project_id,task_id,attempt_id,
                   session_id,role_generation_id,role,service_boot_id,native_session_id,cwd,policy_fingerprint,tool_name,
                   input_digest,input_json,created_at,deadline_at,state,revision,decision_kind,decision_actor,decided_at,updated_at)
                 SELECT id,id,'private','claude','p','t12','a','s','g','implementer','private','private','/private','private',
                   'Bash','private','{}','2026-01-02','2026-01-02','denied',2,'deny',actor,'2026-01-03T00:00:00Z','2026-01-03' FROM actors;"#,
        )?;
        let detailed = grant(everything)?;
        let checks_only = grant(Selection::new(ALL, &[Category::Checks])?)?;
        let tasks_only = grant(ALL.into())?;
        let list = |category: Category| json!({"operation":"list","category":category});
        for (category, fact) in Category::DETAILS.into_iter().zip([
            json!({"type":"task_attempt","phase":"implementation","status":"running","created_at":"2026-01-02T00:00:00Z"}),
            json!({"type":"tool_decision","choice":"denied","revision":2,"decided_at":"2026-01-03T00:00:00Z"}),
            json!({"type":"agent_session","role":"implementer","phase":"implementation","status":"unknown"}),
            json!({"type":"workspace","kind":"separate_copy","state":"ready"}),
            json!({"type":"verification_run","outcome":"passed","finished_at":null}),
        ]) {
            let page = read(&detailed, list(category))?;
            let mut expected = fact;
            expected["reference"] = page["rows"][0]["reference"].clone();
            expected["task"] = json!(reference("task", "p", "t12")?);
            assert_eq!(page["rows"], json!([expected]));
            assert_eq!(
                read(&tasks_only, list(category)),
                Err(ReadRefusal::NotShared)
            );
        }
        store.lock()?.execute(
            "UPDATE sessions SET updated_at='2026-02-01',transcript_last_sequence=9",
            [],
        )?;
        assert!(read(&detailed, list(Category::Activity)).is_ok());
        store
            .lock()?
            .execute("UPDATE attempts SET phase='code_review' WHERE id='a'", [])?;
        let moved = read(&detailed, list(Category::Checks));
        assert_eq!(moved, Err(ReadRefusal::Changed));
        assert_eq!(read(&checks_only, list(Category::Checks))?["total"], 1);
        store.lock()?.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<256)
             INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,created_at)
               SELECT 'c'||i,'a','private','private','[]','/private','running','2026-01-02' FROM n",
            [],
        )?;
        let full = ReadRefusal::CategoryFull(Category::Checks);
        assert_eq!(read(&checks_only, tasks.clone()), Err(full));
        let ended = requests.status(checks_only.id())?.state;
        assert_eq!(ended, ReadState::Changed);
        assert_eq!(grant(everything).err(), Some(full));
        assert_eq!(read(&tasks_only, tasks)?["total"], 30);

        // Opening reads the clock once and proposing reads it twice.
        let readings = Arc::new(AtomicU64::new(3));
        let source = Arc::clone(&readings);
        let decisions = Arc::new(Registry::<()>::with_clock(Box::new(move || {
            let take = |left: u64| left.checked_sub(1);
            let taken = source.fetch_update(Ordering::SeqCst, Ordering::SeqCst, take);
            taken.ok().map(|_| Duration::from_secs(7))
        })));
        let label = |index: usize| decisions.lock().entries[index].label.clone();
        let decided_reader = decisions.open(ALL, Arc::new(()))?;
        let id = decided_reader.id();
        let (_, review) = decisions.propose(&store, id, "p".into(), 1, ALL)?;
        readings.store(1, Ordering::SeqCst);
        let allowed = decisions.allow(id, &review.scope.token)?;
        let expected = RequestRow {
            request: id.to_owned(),
            label: label(0),
            state: ReadState::Allowed,
            requested: ALL.into(),
            shared: Some(ReviewedScope {
                project_id: "p".into(),
                review: review.scope.token.clone(),
                revision: review.scope.revision.clone(),
                access: ALL.into(),
            }),
            seconds_left: Some(600),
        };
        assert_eq!(allowed, expected);
        assert_eq!(readings.load(Ordering::SeqCst), 0);
        assert_eq!(decisions.status(id), Err(ReadRefusal::Unavailable));
        let stopped = RequestRow {
            state: ReadState::Stopped,
            shared: None,
            seconds_left: None,
            ..expected
        };
        for _ in 0..2 {
            assert_eq!(decisions.stop(id).as_ref(), Ok(&stopped));
        }
        readings.store(1, Ordering::SeqCst);
        let refused_reader = decisions.open(ALL, Arc::new(()))?;
        let id = refused_reader.id();
        let (reply, handoff) = decided(decisions.deny(id)?);
        assert!(handoff.is_none());
        assert_eq!(
            reply,
            json!({"kind":"request","request":{"request":id,"label":label(1),"state":"denied",
                "requested":ALL,"shared":null,"seconds_left":null}})
        );

        let interrupted = Arc::clone(&requests);
        let decision = std::thread::spawn(move || {
            let _held = interrupted.live.lock();
            panic!("interrupted decision")
        });
        assert!(decision.join().is_err());
        assert_eq!(
            read(&project_only, project.clone()),
            Err(ReadRefusal::Ended)
        );
        let fresh = grant(ALL.into())?;
        assert_eq!(read(&fresh, project)?["total"], 1);
        #[cfg(target_os = "macos")]
        for (tv_sec, tv_nsec) in [(-1, 0), (0, -1), (0, 1_000_000_000)] {
            assert_eq!(elapsed_from(libc::timespec { tv_sec, tv_nsec }), None);
        }
        drop(store);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
