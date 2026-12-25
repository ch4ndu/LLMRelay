use super::*;
use std::os::unix::fs::DirBuilderExt;

pub(super) fn directory(path: &Path) -> Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path)?;
    fs::File::open(path.parent().unwrap_or(path))?.sync_all()?;
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub instance: String,
    pub sequence: u64,
    pub id: String,
    pub prior: Option<String>,
    pub target: Request,
    pub request: String,
    pub action: String,
    pub preview: String,
    pub registration: String,
    pub generation: String,
    pub repository: String,
    pub repo_id: u64,
    pub repo_node: String,
    pub pr_node: Option<String>,
    pub method: Option<String>,
    pub integration: Option<merge::Integration>,
    pub branch: String,
    pub target_branch: String,
    pub base: String,
    pub target_head: String,
    pub head: String,
    pub actor: String,
    pub actor_id: u64,
    pub visibility: String,
    pub text_hash: String,
    pub published: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_session: Option<(String, Option<i32>)>,
    pub number: Option<u64>,
    pub pr_id: Option<u64>,
    pub state: String,
    pub reason: String,
    pub progress: Vec<String>,
}

fn instance(paths: &InstancePaths, dir: &Path) -> Result<String> {
    let m = fs::symlink_metadata(dir)?;
    ensure!(
        m.is_dir()
            && m.mode() & 0o077 == 0
            && m.uid() == unsafe { libc::geteuid() }
            && dir.canonicalize()? == dir,
        "Check private publication storage."
    );
    json_hash(&(paths.root_key(), m.dev(), m.ino()))
}

pub(super) fn matches_saved(db: &Connection, r: &Record) -> Result<bool> {
    ensure!(operation(&r.id), "Invalid publication identity.");
    let path = Path::new(db.path().context("Missing instance database.")?);
    let paths = InstancePaths::resolve(Some(
        path.parent()
            .and_then(Path::parent)
            .context("Missing instance.")?
            .to_owned(),
    ))?;
    let dir = paths.root.join("pull-requests");
    Ok(paths.database == path
        && r.instance == instance(&paths, &dir)?
        && regular(&dir.join(&r.id), 512 * 1024)? == serde_json::to_vec(r)?)
}

pub(super) fn entries(paths: &InstancePaths) -> Result<Vec<Record>> {
    let dir = paths.root.join("pull-requests");
    if !dir.try_exists()? {
        return Ok(Vec::new());
    }
    let key = instance(paths, &dir)?;
    let mut records = Vec::new();
    for (index, file) in fs::read_dir(dir)?.enumerate() {
        ensure!(index < 8192, "Too many publication files.");
        let file = file?;
        let name = file.file_name();
        let name = name.to_str().context("Unexpected publication file.")?;
        if let Some((id, nonce)) = name
            .strip_prefix('.')
            .and_then(|s| s.strip_suffix(".tmp"))
            .and_then(|s| s.split_once('.'))
        {
            let uuid = Uuid::parse_str(nonce).context("Unexpected publication file.")?;
            let meta = fs::symlink_metadata(file.path())?;
            ensure!(
                operation(id)
                    && uuid.get_version_num() == 4
                    && uuid.to_string() == nonce
                    && meta.is_file()
                    && meta.nlink() == 1
                    && meta.len() <= 512 * 1024
                    && meta.uid() == unsafe { libc::geteuid() }
                    && meta.mode() & 0o077 == 0,
                "Unexpected publication staging file."
            );
            continue;
        }
        ensure!(operation(name), "Unexpected publication file.");
        let r: Record = serde_json::from_slice(&regular(&file.path(), 512 * 1024)?)?;
        ensure!(
            records.len() < 4096
                && r.instance == key
                && operation(&r.id)
                && operation(&r.generation)
                && file.file_name().to_str() == Some(&r.id)
                && target_ok(&r.target)
                && valid_repository(&r.repository)
                && oid(&r.head)
                && oid(&r.base)
                && oid(&r.target_head)
                && r.published.as_deref().is_none_or(oid)
                && r.branch == workspace::branch::task_name(&r.target.task_id)
                && workspace::branch::valid(&r.target_branch)
                && r.number.is_some() == r.pr_id.is_some()
                && r.pr_id.is_some() == r.pr_node.is_some()
                && r.repo_id > 0
                && r.actor_id > 0
                && login(&r.actor)
                && matches!(r.visibility.as_str(), "public" | "private" | "internal")
                && matches!(
                    r.action.as_str(),
                    "create" | "open" | "update" | "refresh" | "merge" | "rework"
                )
                && (r.pending()
                    || matches!(
                        r.state.as_str(),
                        "failed" | "pushed" | "open" | "merged" | "rework" | "closed"
                    ))
                && (r.state == "merged") == r.integration.is_some()
                && r.integration.as_ref().is_none_or(|proof| proof.valid(&r))
                && r.progress.len() <= 16
                && r.progress.last() == Some(&r.reason),
            "Publication history changed."
        );
        records.push(r);
    }
    records.sort_by_key(|r| r.sequence);
    let mut latest = std::collections::HashMap::new();
    let mut operations = std::collections::HashSet::new();
    for (i, r) in records.iter().enumerate() {
        ensure!(
            r.sequence == i as u64
                && operations.insert(r.id.to_ascii_lowercase())
                && latest.insert(&r.target.task_id, &r.id) == r.prior.as_ref(),
            "Publication history is incomplete. Keep the original instance."
        );
    }
    Ok(records)
}

impl Record {
    // A restored database may precede several durable journal writes.
    pub fn can_advance_to(&self, next: &Self) -> bool {
        match (
            self.action.as_str(),
            self.state.as_str(),
            next.state.as_str(),
        ) {
            ("create" | "update", "interrupted", "interrupted" | "failed")
            | ("create", "interrupted" | "failed", "pushing" | "pushed" | "creating" | "open")
            | ("create", "pushing", "failed" | "pushed" | "creating" | "open")
            | ("create" | "open", "creating", "creating" | "pushed" | "open")
            | ("create", "pushed", "creating" | "open")
            | ("update", "interrupted" | "failed", "updating" | "open")
            | ("update", "updating", "failed" | "open")
            | ("merge", "merging", "queued" | "failed" | "open" | "merged")
            | ("merge", "failed", "open")
            | ("rework", "interrupted", "failed" | "rework") => true,
            // After a successful hook the initial pre-push checkpoint and
            // a later rejected push can both be stored as failed.
            ("create" | "update", "failed", "failed") | ("create", "pushed", "pushed") => {
                next.progress.len() >= self.progress.len() + 2
            }
            _ => false,
        }
    }

    pub fn pending(&self) -> bool {
        matches!(
            self.state.as_str(),
            "pushing" | "creating" | "updating" | "interrupted" | "merging" | "queued"
        )
    }
    pub fn persist(&mut self, paths: &InstancePaths, state: &str, reason: &str) -> Result<()> {
        // A failed first save is already a persistence attempt, even before directory creation.
        self.state = state.into();
        let dir = paths.root.join("pull-requests");
        if !dir.try_exists()? {
            directory(&dir)?
        }
        let key = instance(paths, &dir)?;
        if self.instance.is_empty() {
            self.instance = key.clone()
        }
        ensure!(
            self.instance == key && operation(&self.id),
            "Publication storage changed."
        );
        self.reason = reason.into();
        self.progress.push(reason.into());
        ensure!(
            (state == "merged") == self.integration.is_some()
                && self
                    .integration
                    .as_ref()
                    .is_none_or(|proof| proof.valid(self)),
            "Check the verified merge record."
        );
        let bytes = serde_json::to_vec(self)?;
        ensure!(bytes.len() <= 512 * 1024, "Publication history is full.");
        crate::config::atomic_write_mode(&dir.join(&self.id), &bytes, Some(0o600))?;
        fs::File::open(dir)?.sync_all()?;
        Ok(())
    }
    pub fn save(&mut self, app: &Application, state: &str, reason: &str) -> Result<()> {
        self.persist(&app.paths, state, reason)?;
        let mut db = app.store.lock()?;
        let tx = db.transaction()?;
        super::reconcile::write(&tx, self)?;
        tx.commit()?;
        Ok(())
    }
}
