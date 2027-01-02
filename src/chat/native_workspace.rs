use super::{protection, Refused};
use crate::{
    operations::Application,
    workspace::{chat as checkouts, inspect_for_registration},
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(super) const MOVED: &str =
    "The folder or its Git registration changed. Review the location again.";

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Selection {
    Checkout {
        project_id: String,
        project_version: i64,
        checkout_id: String,
    },
    Folder {
        path: String,
    },
    // An empty struct variant keeps unknown fields refused.
    Scratch {},
}

impl Selection {
    pub(super) fn valid(&self) -> bool {
        match self {
            Self::Checkout {
                project_id,
                project_version,
                checkout_id,
            } => !project_id.is_empty() && *project_version > 0 && checkout_id.len() == 64,
            Self::Folder { path } => Path::new(path).is_absolute(),
            Self::Scratch {} => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Checkout,
    Folder,
    Scratch,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Project {
    pub id: String,
    pub version: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Repository {
    pub identity: String,
    pub root: PathBuf,
    pub common_directory: PathBuf,
    pub evidence: String,
}

impl Repository {
    fn containing(folder: &Path) -> Result<Option<Self>> {
        for parent in folder.ancestors() {
            match fs::symlink_metadata(parent.join(".git")) {
                Ok(_) => {
                    let repo = inspect_for_registration(parent)?;
                    return Ok(Some(Self {
                        evidence: checkouts::checkout_evidence(&repo.root, &repo.common_directory)?,
                        identity: repo.identity,
                        root: repo.root,
                        common_directory: repo.common_directory,
                    }));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(None)
    }
}

// The physical evidence omits branch and head, which the user may change freely.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Location {
    pub kind: Kind,
    pub path: PathBuf,
    pub folder_key: String,
    pub project: Option<Project>,
    pub repository: Option<Repository>,
}

impl Location {
    pub(super) fn select(
        app: &Application,
        home: &Path,
        selection: &Selection,
        id: &str,
    ) -> Result<Self> {
        match selection {
            Selection::Checkout {
                project_id,
                project_version,
                checkout_id,
            } => {
                let checkout =
                    checkouts::select(&app.store, project_id, *project_version, checkout_id)
                        .context(Refused(MOVED))?;
                Ok(Self {
                    kind: Kind::Checkout,
                    folder_key: protection::folder_key(&checkout.root)?,
                    path: checkout.root.clone(),
                    project: Some(Project {
                        id: project_id.clone(),
                        version: *project_version,
                    }),
                    repository: Some(Repository {
                        identity: checkout.identity,
                        root: checkout.root,
                        common_directory: checkout.common_directory,
                        evidence: checkout.evidence,
                    }),
                })
            }
            Selection::Folder { path } => Self::at(Kind::Folder, PathBuf::from(path)),
            Selection::Scratch {} => {
                Self::at(Kind::Scratch, protection::scratch_folder(app, home, id)?)
            }
        }
    }

    fn at(kind: Kind, path: PathBuf) -> Result<Self> {
        protection::safe_path(&path)?;
        Ok(Self {
            kind,
            folder_key: protection::folder_key(&path)?,
            repository: Repository::containing(&path)?,
            path,
            project: None,
        })
    }

    // Keeps the recorded folder and refreshes only the reviewed project version.
    pub(super) fn reopen(&self, db: &Connection) -> Result<Self> {
        self.verify().context(Refused(MOVED))?;
        let mut location = self.clone();
        if let (Some(project), Some(repository)) = (&mut location.project, &self.repository) {
            project.version = db
                .query_row(
                    "SELECT version FROM projects
                     WHERE id=?1 AND repository_identity=?2 AND internal_purpose IS NULL",
                    params![project.id, repository.identity],
                    |r| r.get(0),
                )
                .optional()?
                .context(Refused(MOVED))?;
        }
        Ok(location)
    }

    pub(super) fn consistent(&self) -> bool {
        self.path.is_absolute()
            && !self.folder_key.is_empty()
            && match self.kind {
                Kind::Checkout => {
                    self.project.is_some()
                        && self
                            .repository
                            .as_ref()
                            .is_some_and(|repo| repo.root == self.path)
                }
                Kind::Folder | Kind::Scratch => self.project.is_none(),
            }
    }

    // Starts no process, so a running terminal can be checked often.
    pub(super) fn verify(&self) -> Result<()> {
        ensure!(
            protection::folder_key(&self.path)? == self.folder_key,
            MOVED
        );
        if let Some(repo) = &self.repository {
            ensure!(
                checkouts::checkout_evidence(&repo.root, &repo.common_directory)? == repo.evidence,
                MOVED
            );
        }
        Ok(())
    }

    // Project settings may change after the terminal opens. Its repository may not.
    pub(super) fn require_registered(&self, db: &Connection, chat: &str) -> Result<()> {
        let (Some(project), Some(repository)) = (&self.project, &self.repository) else {
            return Ok(());
        };
        let current = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects p WHERE p.id=?1 AND p.repository_identity=?2
             AND p.internal_purpose IS NULL AND (p.version=?3 OR EXISTS(
                SELECT 1 FROM chats c WHERE c.id=?4 AND c.state='open' AND c.project_id=p.id)))",
            params![project.id, repository.identity, project.version, chat],
            |r| r.get::<_, bool>(0),
        )?;
        ensure!(current, Refused(MOVED));
        Ok(())
    }
}

// SQL that is true while Chat must hold `project`. Only a terminal whose single
// opening receipt names this project and its recorded folder lets separate
// worktrees continue. Missing or malformed evidence keeps the hold.
pub(crate) fn project_hold(project: &str) -> String {
    format!(
        "EXISTS(SELECT 1 FROM chat_project_leases held
           JOIN chats holder ON holder.id=held.chat_id
           WHERE held.project_id={project} AND coalesce(
             holder.state IN ('opening','open','closing') AND holder.keyboard_requested=1
             AND holder.project_id=held.project_id
             AND holder.repository_identity=held.repository_identity
             AND 1=(SELECT count(*) FROM operation_receipts opened
               WHERE opened.actor_key='desktop_chat' AND opened.operation_kind='chat_command'
               AND json_extract(opened.result_json,'$.state')='opening'
               AND json_extract(opened.result_json,'$.entity_kind')='chat'
               AND json_extract(opened.result_json,'$.entity_id')=holder.id
               AND json_extract(opened.result_json,'$.detail.native.version')=1
               AND json_extract(opened.result_json,'$.detail.native.location.kind')='checkout'
               AND json_extract(opened.result_json,'$.detail.native.location.project.id')=holder.project_id
               AND json_extract(opened.result_json,'$.detail.native.location.path')=holder.folder
               AND json_extract(opened.result_json,'$.detail.native.location.folder_key')=holder.folder_key
               AND json_extract(opened.result_json,'$.detail.native.location.repository.identity')
                   =holder.repository_identity),0)=0)"
    )
}
