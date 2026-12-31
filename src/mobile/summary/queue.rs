use super::{check_deadline, monitor_selection, projects, setup_status, view, Feature, Scope};
use crate::mobile::transport::{Failure, Group, Page};
use crate::operations::Application;
use anyhow::{ensure, Context, Result};
use rusqlite::params;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::time::Instant;

const VERSION: u8 = 1;
// Each entry holds bounded codes and row numbers. Refuse a window that
// cannot fit instead of returning an incomplete page or an invented count.
const MAX_RANKED: usize = 65_536;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(in crate::mobile) struct Queue {
    pub offset: u32,
    pub limit: u32,
    pub needs_only: bool,
    #[serde(default, deserialize_with = "present")]
    pub queue_view_version: Option<u8>,
    #[serde(default, deserialize_with = "group")]
    pub group: Option<Group>,
    #[serde(default, deserialize_with = "present")]
    pub priority: Option<i64>,
}

fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    input: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
}

fn group<'de, D: Deserializer<'de>>(input: D) -> Result<Option<Group>, D::Error> {
    let name = String::deserialize(input)?;
    Group::deserialize(serde::de::value::StrDeserializer::new(&name)).map(Some)
}

impl Queue {
    fn validate(&self) -> Result<()> {
        ensure!((1..=50).contains(&self.limit), Failure::Invalid);
        match self.queue_view_version {
            None => ensure!(
                self.group.is_none() && self.priority.is_none(),
                Failure::Invalid
            ),
            Some(VERSION) => ensure!(
                !self.needs_only || self.group.is_none_or(|g| g == Group::Needs),
                Failure::Invalid
            ),
            Some(_) => return Err(Failure::Unsupported.into()),
        }
        Ok(())
    }

    fn matches(&self, group: Group, priority: i64) -> bool {
        (!self.needs_only || group == Group::Needs)
            && self.group.is_none_or(|wanted| wanted == group)
            && self.priority.is_none_or(|wanted| wanted == priority)
    }
}

pub(in crate::mobile) fn queue(app: &Application, scope: &Scope, query: Queue) -> Result<Value> {
    drop(scope.authorize()?);
    query.validate()?;
    ensure!(
        scope.config.features.contains(&Feature::Monitor),
        Failure::Unauthorized
    );
    let mut connection = app.store.lock()?;
    let db = connection.transaction()?;
    let start = Instant::now();
    let mut projects = projects(&db, Some(&scope.config.projects))?;
    for project in &mut projects {
        check_deadline(start)?;
        project.setup = setup_status(&db, &project.project, app.service_boot_id())?;
    }
    check_deadline(start)?;
    let mut statement = db.prepare(&format!(
        "{} ORDER BY m.project_id,m.task_id",
        monitor_selection()
    ))?;
    let mut rows = statement.query(params![
        serde_json::to_string(&scope.config.projects)?,
        Option::<String>::None,
        app.service_boot_id()
    ])?;
    let mut scoped_total = 0_u32;
    let mut total = 0_u32;
    let mut needs_count = 0_u32;
    let offset = query.offset as usize;
    let end = offset.saturating_add(query.limit as usize);
    let mut ranked = BTreeMap::new();
    let mut discarded = 0;
    while let Some(row) = rows.next()? {
        check_deadline(start)?;
        let summary = view(app, &db, row, scope, start, None)?.summary;
        let status = &summary.status;
        scoped_total = scoped_total.checked_add(1).context(Failure::Blocked)?;
        ensure!(scoped_total <= i32::MAX as u32, Failure::Blocked);
        if status.group == Group::Needs {
            needs_count += 1;
        }
        if !query.matches(status.group, status.priority) {
            continue;
        }
        total += 1;
        // A filtered result cannot have more rows beyond the offset than
        // the whole scope. Keep the shorter end, including zero for a miss.
        let tail = row.get::<_, usize>("scope_size")?.saturating_sub(offset);
        let keep = end.min(tail);
        if keep == 0 {
            continue;
        }
        let key = (
            status.group,
            Reverse(status.change_at),
            Reverse(status.priority),
            scoped_total,
        );
        ranked.insert(key, summary);
        if ranked.len() > keep {
            if tail < end {
                ranked.pop_first();
                discarded += 1;
            } else {
                ranked.pop_last();
            }
        }
        ensure!(ranked.len() <= MAX_RANKED, Failure::Busy);
    }
    check_deadline(start)?;
    let skip = offset.checked_sub(discarded).context(Failure::Blocked)?;
    let mut tasks = Vec::new();
    for summary in ranked.into_values().skip(skip).take(query.limit as usize) {
        check_deadline(start)?;
        tasks.push(summary.task(app, &db)?);
    }
    let features = serde_json::from_value(serde_json::to_value(&scope.config.features)?)?;
    let page = serde_json::to_value(Page {
        features,
        projects,
        queue_view_version: Some(VERSION),
        scoped_total: Some(scoped_total),
        total,
        needs_count,
        offset: query.offset,
        tasks,
    })?;
    check_deadline(start)?;
    Ok(page)
}
