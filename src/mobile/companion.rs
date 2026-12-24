use super::access::{Feature, Scope};
use super::receipts::{self, Intent};
use super::transport::{operation_uuid, Failure};
use super::{conversation, delegation, delivery, evidence, inbox, summary};
use crate::operations::Application;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

pub(super) const AVAILABLE: &[Feature] = &[
    Feature::Monitor,
    Feature::Guidance,
    Feature::Permission,
    Feature::History,
    Feature::Review,
    Feature::Output,
    Feature::Feedback,
    Feature::Chat,
    Feature::Draft,
    Feature::Start,
    Feature::Schedule,
    Feature::Control,
    Feature::Publish,
    Feature::Merge,
];

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Target {
    Project {},
    Task { task: String },
}

impl Target {
    pub(crate) fn task(&self) -> Option<&str> {
        match self {
            Self::Project {} => None,
            Self::Task { task } => Some(task),
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Key {
    #[serde(deserialize_with = "operation_uuid")]
    pub operation: Uuid,
    pub project: String,
    pub target: Target,
    pub feature: Feature,
}

#[derive(Deserialize, Serialize)]
#[serde(
    tag = "feature",
    content = "payload",
    rename_all = "lowercase",
    deny_unknown_fields
)]
pub(super) enum Body {
    History(inbox::Request),
    Review(evidence::Request),
    Output(evidence::Request),
    Feedback(evidence::Request),
    Chat(conversation::Request),
    Draft(delegation::Request),
    Start(delegation::Request),
    Schedule(delegation::Request),
    Control(delegation::Request),
    Publish(delivery::Request),
    Merge(delivery::Request),
}

impl Body {
    fn feature(&self) -> Feature {
        match self {
            Self::History(_) => Feature::History,
            Self::Review(_) => Feature::Review,
            Self::Output(_) => Feature::Output,
            Self::Feedback(_) => Feature::Feedback,
            Self::Chat(_) => Feature::Chat,
            Self::Draft(_) => Feature::Draft,
            Self::Start(_) => Feature::Start,
            Self::Schedule(_) => Feature::Schedule,
            Self::Control(_) => Feature::Control,
            Self::Publish(_) => Feature::Publish,
            Self::Merge(_) => Feature::Merge,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Input {
    Read {
        project: String,
        target: Target,
        body: Body,
    },
    Write {
        key: Key,
        #[serde(rename = "projectVersion")]
        project_version: i64,
        version: i64,
        body: Body,
    },
    Status {
        key: Key,
    },
}

pub(crate) struct Call<'a> {
    pub app: &'a Application,
    pub scope: &'a Scope,
    pub project: &'a str,
    pub target: &'a Target,
    pub feature: Feature,
    pub intent: Option<&'a Intent>,
    pub check_peer: &'a dyn Fn() -> Result<()>,
}

pub(crate) fn check_target(
    db: &Connection,
    scope: &Scope,
    project: &str,
    target: &Target,
    feature: Feature,
) -> Result<(i64, i64)> {
    ensure!(
        summary::id(project) && target.task().is_none_or(summary::id),
        Failure::Invalid
    );
    ensure!(
        scope.allows(project, feature) && scope.allows(project, Feature::Monitor),
        Failure::Unauthorized
    );
    crate::store::require_current_schema(db)?;
    let project_version: i64 = db
        .query_row(
            "SELECT version FROM projects WHERE id=?1 AND internal_purpose IS NULL",
            [project],
            |r| r.get(0),
        )
        .optional()?
        .context(Failure::Replaced)?;
    let version = if let Some(task) = target.task() {
        ensure!(summary::task_exists(db, project, task)?, Failure::Replaced);
        db.query_row(
            "SELECT version FROM tasks WHERE project_id=?1 AND id=?2",
            params![project, task],
            |r| r.get(0),
        )?
    } else {
        project_version
    };
    Ok((project_version, version))
}

impl Call<'_> {
    pub(crate) fn read<T: Serialize>(
        &self,
        project: impl FnOnce(&Connection, i64, i64) -> Result<T>,
    ) -> Result<Value> {
        ensure!(self.intent.is_none(), Failure::Invalid);
        let db = self.app.store.lock()?;
        let _grant = self.scope.authorize()?;
        (self.check_peer)()?;
        ensure!(!self.app.is_draining(), Failure::Blocked);
        let (pv, version) = check_target(&db, self.scope, self.project, self.target, self.feature)?;
        let data = project(&db, pv, version)?;
        Ok(
            json!({"project":self.project,"target":self.target,"feature":self.feature,
            "projectVersion":pv,"version":version,"value":data}),
        )
    }

    pub(crate) fn write(&self) -> Result<&Intent> {
        self.intent.context(Failure::Invalid)
    }
}

pub(super) fn dispatch(
    app: &Application,
    scope: &Scope,
    check_peer: &dyn Fn() -> Result<()>,
    input: Input,
) -> Result<Value> {
    check_peer()?;
    drop(scope.authorize()?);
    ensure!(!app.is_draining(), Failure::Blocked);
    let (project, target, body, intent) = match input {
        Input::Status { key } => return receipts::status(app, scope, &key, None),
        Input::Read {
            project,
            target,
            body,
        } => (project, target, body, None),
        Input::Write {
            key,
            project_version,
            version,
            body,
        } => {
            ensure!(
                body.feature() == key.feature && project_version >= 0 && version >= 0,
                Failure::Invalid
            );
            ensure!(
                !matches!(
                    key.feature,
                    Feature::History | Feature::Review | Feature::Output
                ),
                Failure::Invalid
            );
            let hash = crate::store::json_hash(&(&key, project_version, version, &body))?;
            let intent = Intent::new(scope, &key, project_version, version, hash)?;
            if let Some(receipt) = intent.existing(app, scope)? {
                return Ok(receipt);
            }
            (key.project, key.target, body, Some(intent))
        }
    };
    let feature = body.feature();
    check_target(&*app.store.lock()?, scope, &project, &target, feature)?;
    let call = Call {
        app,
        scope,
        project: &project,
        target: &target,
        feature,
        intent: intent.as_ref(),
        check_peer,
    };
    match body {
        Body::History(query) => inbox::handle(&call, query),
        Body::Review(query) | Body::Output(query) | Body::Feedback(query) => {
            evidence::handle(&call, query)
        }
        Body::Chat(query) => conversation::handle(&call, query),
        Body::Draft(query) | Body::Start(query) | Body::Schedule(query) | Body::Control(query) => {
            delegation::handle(&call, query)
        }
        Body::Publish(query) | Body::Merge(query) => delivery::handle(&call, query),
    }
}
