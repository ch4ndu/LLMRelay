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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_identity: Option<String>,
    pub repo_id: u64,
    pub repo_node: String,
    pub pr_node: Option<String>,
    pub method: Option<String>,
    pub integration: Option<merge::Integration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub combined: Option<publication::combined::Proof>,
    pub branch: String,
    pub target_branch: String,
    pub base: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_input: Option<workspace::overlay::Input>,
    pub target_head: String,
    pub head: String,
    pub actor: String,
    pub actor_id: u64,
    pub visibility: String,
    pub text_hash: String,
    pub published: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpublished_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovered_create: Option<String>,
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
                && file.file_name().to_str() == Some(&r.id)
                && r.structurally_valid(),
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

pub(super) fn require_available(db: &Connection, repository: &str, task: &str) -> Result<()> {
    let conflict: bool = db.query_row(
        "WITH related AS (SELECT a.id FROM attempts a JOIN tasks t ON t.id=a.task_id
          JOIN projects p ON p.id=t.project_id WHERE p.repository_identity=?1)
         SELECT EXISTS(SELECT 1 FROM delivery_holds WHERE (repository_identity=?1 OR repository_identity IS NULL)
                   AND task_id IS NOT ?2)
         OR EXISTS(SELECT 1 FROM chat_project_leases WHERE repository_identity=?1)
         OR EXISTS(SELECT 1 FROM chats WHERE repository_identity=?1 AND state!='closed')
         OR EXISTS(SELECT 1 FROM occupied_claims WHERE repository_identity=?1)
         OR EXISTS(SELECT 1 FROM trip_setup_operations s JOIN projects p ON p.id=s.project_id
                   WHERE p.repository_identity=?1 AND s.state IN ('applying','recovery_required'))
         OR EXISTS(SELECT 1 FROM cmux_task_workspaces m JOIN tasks t ON t.id=m.task_id JOIN projects p ON p.id=t.project_id
                   WHERE p.repository_identity=?1 AND m.state IN ('opening','open','unknown'))
         OR EXISTS(SELECT 1 FROM workspace_setup_runs s JOIN workspaces w ON w.id=s.workspace_id
                   WHERE w.repository_identity=?1 AND s.state='preparing')
         OR EXISTS(SELECT 1 FROM workspace_cleanup c JOIN tasks t ON t.id=c.task_id JOIN projects p ON p.id=t.project_id
                   WHERE p.repository_identity=?1 AND c.intent IS NOT NULL AND c.remaining_count>0)
         OR EXISTS(SELECT 1 FROM check_runs WHERE attempt_id IN related
                   AND status IN ('launch_reserved','running','launch_ambiguous','recovery_required'))
         OR EXISTS(SELECT 1 FROM launch_permits WHERE attempt_id IN related AND state='issued')
         OR EXISTS(SELECT 1 FROM permission_requests WHERE attempt_id IN related
                   AND (state='pending' OR delivery_state IN ('reserved','unknown')))
         OR EXISTS(SELECT 1 FROM freeze_intents WHERE attempt_id IN related AND state IN ('reserved','capturing','recovery_required'))
         OR EXISTS(SELECT 1 FROM rework_intents WHERE parent_attempt_id IN related AND state IN ('materializing','recovery_required'))
         OR EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
                   WHERE g.attempt_id IN related AND s.status NOT IN ('exited','launch_failed'))",
        params![repository, task], |row| row.get(0))?;
    ensure!(!conflict, "Finish conflicting repository work, close the chat or resolve pending delivery before publishing.");
    target::settlement::require_settled(db, Some(repository))
}

impl Record {
    pub(super) fn structurally_valid(&self) -> bool {
        operation(&self.id)
            && operation(&self.generation)
            && target_ok(&self.target)
            && valid_repository(&self.repository)
            && oid(&self.head)
            && oid(&self.base)
            && self
                .selected_input
                .as_ref()
                .is_none_or(|input| input.valid() && input.commit == self.base)
            && oid(&self.target_head)
            && self.published.as_deref().is_none_or(oid)
            && (self.unpublished_target.is_none() || self.proven_unpublished())
            && self.branch == workspace::branch::task_name(&self.target.task_id)
            && workspace::branch::valid(&self.target_branch)
            && self.number.is_some() == self.pr_id.is_some()
            && self.pr_id.is_some() == self.pr_node.is_some()
            && self.repo_id > 0
            && self.actor_id > 0
            && login(&self.actor)
            && matches!(self.visibility.as_str(), "public" | "private" | "internal")
            && matches!(
                self.action.as_str(),
                "create" | "open" | "update" | "refresh" | "merge" | "rework"
            )
            && (self.pending()
                || matches!(
                    self.state.as_str(),
                    "failed" | "pushed" | "open" | "merged" | "rework" | "closed"
                ))
            && (self.state == "merged") == self.integration.is_some()
            && self
                .integration
                .as_ref()
                .is_none_or(|proof| proof.valid(self))
            && self
                .combined
                .as_ref()
                .is_none_or(|proof| proof.matches(self))
            && self.progress.len() <= 16
            && self.progress.last() == Some(&self.reason)
    }

    pub(super) fn completed_rework(
        &self,
        db: &Connection,
        attempt: &str,
        generation: &str,
        head: &str,
    ) -> Result<bool> {
        self.transferred_to(db, attempt, generation, head, "owned")
    }

    fn transferred_to(
        &self,
        db: &Connection,
        attempt: &str,
        generation: &str,
        head: &str,
        owner: &str,
    ) -> Result<bool> {
        if self.action != "rework"
            || self.state != "rework"
            || self.published.as_ref() != Some(&self.head)
            || self.pr_id.is_none()
        {
            return Ok(false);
        }
        let accepted = crate::workflow::task_access::accepted_result(db)?.accepted;
        // There may be local rework rounds between two published revisions.
        Ok(db.query_row(
            &format!(
                "WITH RECURSIVE lineage(id,operation,snapshot) AS (
               SELECT o.attempt_id,NULL,NULL FROM task_branch_owners o
               JOIN tasks t ON t.id=o.task_id JOIN projects p ON p.id=t.project_id
               JOIN workspaces w ON w.id=o.workspace_id AND w.attempt_id=o.attempt_id
               WHERE o.attempt_id=?1 AND o.generation=?2 AND o.head=?3 AND o.state=?15
                 AND o.task_id=?4 AND o.branch=?5 AND t.project_id=?6
                 AND w.repository_identity=p.repository_identity
                 AND (?7 IS NULL OR w.repository_identity=?7)
               UNION
               SELECT p.attempt_id,i.operation_id,i.snapshot_id FROM lineage l
               JOIN task_branch_owners o ON o.attempt_id=l.id
               JOIN attempts a ON a.id=l.id AND a.task_id=o.task_id AND a.parent_attempt_id=o.parent
               JOIN rework_intents i ON i.new_attempt_id=a.id AND i.parent_attempt_id=o.parent
                 AND i.state='completed'
               JOIN workspaces w ON w.id=o.workspace_id AND w.attempt_id=a.id AND w.state='ready'
                 AND w.base_revision=a.base_revision
                 AND json_extract(w.policy_json,'$.lineage_snapshot_id')=i.snapshot_id
               JOIN task_branch_owners p ON p.attempt_id=o.parent AND p.task_id=o.task_id
                 AND p.branch=o.branch AND p.state='retained'
               JOIN attempts b ON b.id=p.attempt_id AND b.task_id=p.task_id AND b.status='reworked'
                 AND b.base_revision=a.base_revision AND b.rowid<a.rowid
               JOIN workspaces v ON v.id=p.workspace_id AND v.attempt_id=b.id AND v.state='ready'
                 AND v.repository_identity=w.repository_identity AND v.base_revision=b.base_revision
                 AND v.path!=w.path
               JOIN snapshots s ON s.id=i.snapshot_id AND s.attempt_id=b.id
                 AND s.workspace_id=v.id AND s.complete=1 AND s.candidate_head=p.head
                 AND s.snapshot_base=p.head AND s.original_base=b.base_revision
                 AND s.workspace_hash=s.manifest_hash)
             SELECT EXISTS(SELECT 1 FROM lineage l
               JOIN attempts a ON a.id=l.id AND a.accepted_snapshot_id=l.snapshot
               JOIN snapshots s ON s.id=l.snapshot AND s.manifest_hash=a.candidate_hash
               JOIN task_branch_owners o ON o.attempt_id=l.id
               WHERE l.id=?8 AND l.operation=?9 AND l.snapshot=?10 AND a.candidate_hash=?11
                 AND {accepted} AND a.base_revision=?12
                 AND o.head=?13 AND o.generation=?14)"
            ),
            params![
                attempt,
                generation,
                head,
                self.target.task_id,
                self.branch,
                self.target.project_id,
                self.repository_identity,
                self.target.attempt_id,
                self.id,
                self.target.snapshot_id,
                self.target.candidate_hash,
                self.base,
                self.head,
                self.generation,
                owner
            ],
            |row| row.get(0),
        )?)
    }

    pub(super) fn reviewed_source(
        &self,
        db: &Connection,
        s: &target::model::Source,
    ) -> Result<bool> {
        if self.pending()
            || self.target.task_id != s.task_id
            || self.branch != s.branch
            || self.base != s.base
        {
            return Ok(false);
        }
        if self.target.attempt_id != s.attempt_id {
            return self.completed_rework(db, &s.attempt_id, &s.branch_generation, &s.head);
        }
        Ok(self.state != "rework"
            && self.head == s.head
            && self.generation == s.branch_generation
            && self.target.candidate_hash == s.candidate_hash
            && Some(&self.target.snapshot_id) == s.accepted_snapshot_id.as_ref())
    }

    pub(super) fn precedes(&self, db: &Connection, next: &Self, current: &str) -> Result<bool> {
        if !self.same_series(next)
            || self.state == "merged"
            || (self.pending()
                && (self.action == "rework" || next.action != "refresh" || next.pending()))
            || (self.pr_id.is_some()
                && (self.pr_id != next.pr_id
                    || self.pr_node != next.pr_node
                    || self.number != next.number))
            || (next.published != self.published && next.published.as_ref() != Some(&next.head))
            || (next.state == "rework"
                && (self.pr_id.is_none() || self.published.as_ref() != Some(&self.head)))
        {
            return Ok(false);
        }
        if self.target.attempt_id == next.target.attempt_id {
            return Ok(self.state != "rework"
                && self.target == next.target
                && self.generation == next.generation
                && self.head == next.head);
        }
        let owner = if next.target.attempt_id == current {
            "owned"
        } else {
            "retained"
        };
        self.transferred_to(
            db,
            &next.target.attempt_id,
            &next.generation,
            &next.head,
            owner,
        )
    }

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

    fn no_publication(&self) -> bool {
        self.published.is_none()
            && self.number.is_none()
            && self.pr_id.is_none()
            && self.pr_node.is_none()
            && self.integration.is_none()
    }

    pub fn proven_unpublished(&self) -> bool {
        self.state == "failed"
            && self.action == "create"
            && self.unpublished_target.as_ref() == Some(&self.target_head)
            && self.recovered_create.is_none()
            && self.no_publication()
            && self.hook_session.is_none()
    }

    fn same_series(&self, prior: &Record) -> bool {
        self.registration == prior.registration
            && self.repository == prior.repository
            && self.repo_id == prior.repo_id
            && self.repo_node == prior.repo_node
            && self.branch == prior.branch
            && self.target_branch == prior.target_branch
            && self.base == prior.base
            && self.selected_input == prior.selected_input
            && self.actor == prior.actor
            && self.actor_id == prior.actor_id
            && self.visibility == prior.visibility
    }

    fn same_destination(&self, prior: &Record) -> bool {
        self.same_series(prior)
            && self.target == prior.target
            && self.generation == prior.generation
            && self.repository_identity.is_some()
            && self.repository_identity == prior.repository_identity
            && self.target_head == prior.target_head
            && self.head == prior.head
    }

    fn recovery_key(&self, prior: &Record) -> Result<Option<String>> {
        if prior.state != "interrupted"
            || prior.action != "create"
            || prior.hook_session.is_none()
            || prior.recovered_create.is_some()
            || !prior.no_publication()
            || self.action != "refresh"
            || self.prior.as_ref() != Some(&prior.id)
            || self.hook_session.is_some()
            || !self.no_publication()
            || !self.same_destination(prior)
        {
            return Ok(None);
        }
        Ok(Some(json_hash(&(
            prior,
            &self.id,
            &self.request,
            &self.preview,
        ))?))
    }

    pub fn recovers_create(&self, prior: &Record) -> Result<bool> {
        Ok(self.state == "failed"
            && self.recovered_create.is_some()
            && self.recovered_create == self.recovery_key(prior)?)
    }

    pub fn require_stopped_hook(&self) -> Result<()> {
        let (boot, session) = self
            .hook_session
            .as_ref()
            .context("Cannot confirm the interrupted pre-push check stopped.")?;
        let current = crate::supervisor::system_boot_identity()?;
        ensure!(
            crate::supervisor::boot_identity_proves_reboot(boot, &current)
                || (boot == &current
                    && match session {
                        Some(id) => runners::session_stopped(*id)?,
                        None => false,
                    }),
            "Cannot confirm the interrupted pre-push check stopped. Restart the Mac and refresh."
        );
        Ok(())
    }

    pub fn confirm_stopped_create(
        &mut self,
        prior: &Record,
        remote: &github::Remote,
    ) -> Result<()> {
        self.recovered_create = None;
        prior.require_stopped_hook()?;
        if remote.repo_id == self.repo_id
            && remote.node == self.repo_node
            && remote.actor == self.actor
            && remote.actor_id == self.actor_id
            && remote.visibility == self.visibility
            && remote.target == self.target_head
            && remote.head.is_none()
            && remote.pr.is_none()
        {
            self.recovered_create = self.recovery_key(prior)?;
        }
        Ok(())
    }

    pub fn failed_push(
        &mut self,
        app: &Application,
        remote: &github::Remote,
        reason: &str,
    ) -> Result<()> {
        if self.action == "create" {
            ensure!(
                remote.repo_id == self.repo_id
                    && remote.node == self.repo_node
                    && remote.target == self.target_head
                    && remote.head.is_none()
                    && remote.pr.is_none(),
                "Check the publication destination before continuing."
            );
            self.unpublished_target = Some(remote.target.clone());
        }
        self.save(app, "failed", reason)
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
        if state != "failed" {
            self.unpublished_target = None;
            self.recovered_create = None;
        }
        self.reason = reason.into();
        self.progress.push(reason.into());
        ensure!(
            (self.unpublished_target.is_none() || self.proven_unpublished())
                && (state == "merged") == self.integration.is_some()
                && self
                    .combined
                    .as_ref()
                    .is_none_or(|proof| proof.matches(self))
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

    fn require_confirmation(
        &self,
        db: &Connection,
        observed: &publication::combined::Confirmation,
    ) -> Result<()> {
        let prior = &observed.prior;
        ensure!(
            self.prior.as_ref() == Some(&prior.id)
                && self.same_destination(prior)
                && self.number == prior.number
                && self.pr_id == prior.pr_id
                && self.pr_node == prior.pr_node
                && self.text_hash == prior.text_hash
                && self.combined == prior.combined
                && self.method == prior.method
                && self.published == prior.published,
            "Refresh the original pull request before confirming the squash."
        );
        observed.recheck(
            db,
            self.integration
                .as_ref()
                .context("Missing squash result.")?,
        )
    }

    pub fn save(&mut self, app: &Application, state: &str, reason: &str) -> Result<()> {
        self.save_checked(app, state, reason, None)
    }

    pub fn save_checked(
        &mut self,
        app: &Application,
        state: &str,
        reason: &str,
        confirmation: Option<&publication::combined::Confirmation>,
    ) -> Result<()> {
        // Only a recorded intent can need an outcome after another reader took the lock.
        let _journal = if self.pending() {
            crate::snapshot::comparison::delivery::acquire_for_outcome(&app.paths.artifacts)?
        } else {
            acquire(&app.paths.artifacts)?
        };
        let mut db = app.store.admission_connection()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if self.state.is_empty()
            || self.action == "refresh"
            || matches!(
                state,
                "interrupted" | "pushing" | "updating" | "creating" | "merging"
            )
        {
            require_available(
                &tx,
                self.repository_identity
                    .as_deref()
                    .context("Check the publication repository.")?,
                &self.target.task_id,
            )?;
        }
        if state == "merged"
            || (self.action != "refresh"
                && matches!(
                    state,
                    "interrupted"
                        | "pushing"
                        | "updating"
                        | "creating"
                        | "merging"
                        | "open"
                        | "pushed"
                ))
        {
            if self.action == "refresh" && self.combined.is_some() {
                let observed = confirmation.context("Refresh the verified squash result.")?;
                self.require_confirmation(&tx, observed)?;
                ensure!(
                    !app.is_draining(),
                    "Refresh to check the squash after restart."
                );
            } else {
                publication::combined::current(
                    &tx,
                    &self.target.attempt_id,
                    self.combined.as_ref(),
                )?;
            }
            if self.combined.is_some() {
                checks::evidence(&tx, &self.target)?;
            }
        }
        self.persist(&app.paths, state, reason)?;
        super::reconcile::write(&tx, self)?;
        tx.commit()?;
        Ok(())
    }
}
