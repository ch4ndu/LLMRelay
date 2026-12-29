use super::*;
use crate::snapshot::comparison::delivery::DeliveryLock;
use journal::Record;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Action {
    Push,
    Open,
    Update,
    Merge,
}

impl Action {
    fn command(self) -> &'static str {
        match self {
            Self::Push => "create",
            Self::Open => "open",
            Self::Update => "update",
            Self::Merge => "merge",
        }
    }

    fn state(self) -> &'static str {
        match self {
            Self::Push => "ready",
            Self::Open => "pushed",
            Self::Update => "revised",
            Self::Merge => "open",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Capability {
    Publish,
    Merge,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Outcome {
    Applied,
    Refused,
    Unknown,
}

#[derive(Debug, thiserror::Error)]
#[error("Check the outstanding delivery.")]
pub(crate) struct Pending;

#[derive(Serialize, PartialEq)]
pub(crate) struct Evidence {
    pub key: String,
    pub checks: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Repository {
    pub name: String,
    pub id: u64,
    pub node: String,
}

impl Repository {
    fn matches(&self, r: &Record) -> bool {
        self.name.eq_ignore_ascii_case(&r.repository)
            || self.id == r.repo_id
            || self.node == r.repo_node
    }
}

pub(crate) trait Policy {
    fn allowed(&self) -> bool;
    fn visible_path(&self, path: &str) -> bool;
    fn visible_image(&self, text: &str) -> bool;
    // Use only the supplied connection. This also runs inside the launch guard.
    fn evidence(&self, db: &Connection, target: &Request) -> Result<Evidence>;
    fn available(&self, db: &Connection, repo: &Repository, own: Option<&Link>) -> Result<()>;
}

pub(crate) trait Worker: Policy {
    fn deadline(&self) -> std::time::Instant;
    fn handoff(&self, launch: &mut dyn FnMut(&Connection) -> Result<()>) -> Result<()>;
}

#[derive(Serialize, Clone)]
struct Change {
    path: String,
    before: Option<usize>,
    after: Option<usize>,
}

#[derive(Serialize, Clone)]
struct Commit {
    commit: String,
    parent: String,
    subject: String,
    files: Vec<Change>,
}

#[derive(Default, Serialize, Clone)]
pub(super) struct Inventory {
    changes: Vec<Change>,
    commits: Vec<Commit>,
    bodies: Vec<String>,
    #[serde(skip)]
    paths: std::collections::HashSet<String>,
}

fn plain(policy: &dyn Policy, text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_graphic() || matches!(b, b' ' | b'\n' | b'\t'))
        && policy.visible_image(text)
}

impl Inventory {
    fn index(&mut self, policy: &dyn Policy, bytes: &[u8]) -> Result<usize> {
        let text = std::str::from_utf8(bytes)?;
        ensure!(
            bytes.len() <= 32768 && plain(policy, text),
            "Review file contents locally."
        );
        if let Some(index) = self.bodies.iter().position(|body| body == text) {
            return Ok(index);
        }
        let index = self.bodies.len();
        self.bodies.push(text.into());
        Ok(index)
    }

    pub(super) fn add(
        &mut self,
        policy: &dyn Policy,
        path: &str,
        before: Option<&[u8]>,
        after: Option<&[u8]>,
    ) -> Result<()> {
        self.paths.insert(path.into());
        ensure!(
            self.paths.len() <= 16
                && before != after
                && safe_path(path)
                && policy.visible_path(path)
                && path.split('/').all(|part| !part.starts_with('.')
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))),
            "Review the full change locally."
        );
        let before = before.map(|b| self.index(policy, b)).transpose()?;
        let after = after.map(|b| self.index(policy, b)).transpose()?;
        self.changes.push(Change {
            path: path.into(),
            before,
            after,
        });
        self.bounded()
    }

    pub(super) fn commit(&mut self, parent: &str, commit: &str, subject: &str) -> Result<()> {
        ensure!(!self.changes.is_empty(), "Missing commit evidence.");
        self.commits.push(Commit {
            commit: commit.into(),
            parent: parent.into(),
            subject: subject.into(),
            files: std::mem::take(&mut self.changes),
        });
        self.bounded()
    }

    fn bounded(&self) -> Result<()> {
        ensure!(
            serde_json::to_vec(self)?.len() <= 32768,
            "Review the full changes locally."
        );
        Ok(())
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Projection {
    version: u8,
    state: &'static str,
    action: Action,
    repository: String,
    visibility: String,
    account: String,
    branch: String,
    target: String,
    base: String,
    target_head: String,
    head: String,
    remote_head: Option<String>,
    attempt: String,
    snapshot: String,
    candidate: String,
    title: String,
    body: String,
    pull_url: Option<String>,
    method: Option<String>,
    checks: Vec<String>,
    reviews: Vec<String>,
    #[serde(flatten)]
    inventory: Inventory,
}

#[derive(Serialize)]
pub(crate) struct Review<'a> {
    #[serde(flatten)]
    projection: &'a Projection,
    proof: &'a str,
}

// The adapter retains this in memory. Only Link can be restored from storage.
#[derive(Clone)]
pub(crate) struct Approval {
    projection: Projection,
    repo: Repository,
    identity: String,
    policy: String,
    evidence: String,
    actor_id: u64,
    prior: Option<String>,
    target: Request,
    generation: String,
    registration: String,
    pull: Option<(u64, u64, String)>,
}

impl Approval {
    pub fn identity(&self) -> &str {
        &self.identity
    }
    pub fn action(&self) -> Action {
        self.projection.action
    }
    pub fn target(&self) -> &Request {
        &self.target
    }
    pub fn review<'a>(&'a self, proof: &'a str) -> Result<Review<'a>> {
        ensure!(hash(proof), "Invalid review identity.");
        Ok(Review {
            projection: &self.projection,
            proof,
        })
    }

    fn command(&self, operation_id: String) -> Command {
        Command {
            allow_input: None,
            kind: "pull_request".into(),
            operation_id,
            target: self.target.clone(),
            action: self.action().command().into(),
            preview: self.identity.clone(),
            title: self.projection.title.clone(),
            body: self.projection.body.clone(),
            method: self.projection.method.clone(),
            prior: self.prior.clone(),
            feedback: None,
        }
    }

    fn link(&self, id: Uuid) -> Result<Link> {
        ensure!(id.get_version_num() == 4, "Expected a fresh operation.");
        let command = self.command(id.to_string());
        let p = &self.projection;
        Ok(Link {
            request: json_hash(&command)?,
            id: command.operation_id,
            action: p.action,
            target: command.target,
            prior: command.prior,
            preview: command.preview,
            repository: self.repo.clone(),
            branch: p.branch.clone(),
            head: p.head.clone(),
            remote_head: p.remote_head.clone(),
            pull: self.pull.clone(),
            destination: json_hash(&(
                &self.registration,
                &self.generation,
                &p.target,
                &p.base,
                &p.target_head,
                &p.account,
                self.actor_id,
                &p.visibility,
                json_hash(&(&p.title, &p.body))?,
            ))?,
        })
    }
}

fn hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(crate) fn preview(
    app: &Application,
    target: Request,
    capability: Capability,
    policy: &dyn Policy,
) -> Result<Approval> {
    ensure!(
        target_ok(&target) && policy.allowed(),
        "Review unavailable."
    );
    let history = {
        let _lock = acquire(&app.paths.artifacts)?;
        reconcile::verified(app)?
    };
    ensure!(
        !pull::latest(&history, &target.task_id).is_some_and(Record::pending),
        Pending
    );
    let q = Query {
        target,
        title: None,
        body: None,
        method: None,
        live: true,
    };
    let mut inventory = Inventory::default();
    let review = pull::review(app, &q, &history, Some((&mut inventory, policy)))?;
    let approval = prepare(app, &q.target, &review, inventory, capability, policy, None)?;
    available(&history, &approval)?;
    Ok(approval)
}

pub(super) fn prepare(
    app: &Application,
    target: &Request,
    review: &pull::Review,
    inventory: Inventory,
    capability: Capability,
    policy: &dyn Policy,
    own: Option<&Link>,
) -> Result<Approval> {
    let local = &review.local;
    let remote = &review.remote;
    let view = &review.view;
    let actions = view["actions"].as_array().context("Missing actions.")?;
    let action = match capability {
        Capability::Publish if actions.contains(&json!("create")) => Action::Push,
        Capability::Publish if actions.contains(&json!("open")) => Action::Open,
        Capability::Publish if actions.contains(&json!("update")) => Action::Update,
        Capability::Merge if actions.contains(&json!("merge")) && view["method"] == "merge" => {
            Action::Merge
        }
        _ => bail!("Review this action locally."),
    };
    let repo = Repository {
        name: local.repository.clone(),
        id: remote.repo_id,
        node: remote.node.clone(),
    };
    let title = view["title"].as_str().context("Missing title.")?;
    let body = view["body"].as_str().context("Missing description.")?;
    ensure!(
        policy.allowed()
            && local.input.is_none()
            && local.trip
            && local.hook.is_none()
            && local.base == remote.target
            && hash(&target.candidate_hash)
            && !inventory.commits.is_empty()
            && !inventory.changes.is_empty()
            && valid_text(title, body, None)
            && plain(policy, title)
            && plain(policy, body)
            && operation(&target.snapshot_id)
            && (operation(&target.attempt_id)
                || target
                    .attempt_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                    && plain(policy, &target.attempt_id))
            && [&local.repository, &remote.actor, &local.target]
                .into_iter()
                .all(|s| plain(policy, s) && !s.chars().any(char::is_control)),
        "Review this result locally."
    );
    let observation = merge::constrained(&review.client, remote, local, action == Action::Merge)?;
    let evidence = {
        let db = app.store.lock()?;
        policy.available(&db, &repo, own)?;
        policy.evidence(&db, target)?
    };
    let evidence_key = json_hash(&evidence)?;
    let mut checks = evidence.checks;
    ensure!(
        !evidence.key.is_empty()
            && (1..=32).contains(&checks.len())
            && checks.iter().all(|s| !s.trim().is_empty()
                && s.len() <= 256
                && s != "[Content hidden]"
                && !s.chars().any(char::is_control)
                && plain(policy, s)),
        "Missing current checks."
    );
    let mut reviews = local.reviews.clone();
    if action == Action::Merge {
        checks.push("GitHub checks passed".into());
        reviews.push("GitHub review approved".into());
    } else if let Some(current) = &review.policy {
        checks.push(current.check.into());
        reviews.push(current.review.into());
    }
    let projection = Projection {
        version: 1,
        state: action.state(),
        action,
        repository: repo.name.clone(),
        visibility: remote.visibility.clone(),
        account: remote.actor.clone(),
        branch: local.branch.clone(),
        target: local.target.clone(),
        base: local.base.clone(),
        target_head: remote.target.clone(),
        head: local.head.clone(),
        remote_head: remote.head.clone(),
        attempt: target.attempt_id.clone(),
        snapshot: target.snapshot_id.clone(),
        candidate: target.candidate_hash.clone(),
        title: title.into(),
        body: body.into(),
        pull_url: remote
            .pr
            .as_ref()
            .map(|p| format!("https://github.com/{}/pull/{}", repo.name, p.number)),
        method: (action == Action::Merge).then(|| "merge".into()),
        checks,
        reviews,
        inventory,
    };
    let identity = json_hash(&(
        "constrained_v1",
        view["preview"].as_str().context("Missing preview.")?,
        &projection,
        &observation,
        &evidence_key,
    ))?;
    ensure!(policy.allowed(), "Review expired.");
    Ok(Approval {
        projection,
        repo,
        identity,
        policy: observation,
        evidence: evidence_key,
        actor_id: remote.actor_id,
        prior: serde_json::from_value(view["operation_id"].clone())?,
        target: target.clone(),
        generation: local.generation.clone(),
        registration: local.registration.clone(),
        pull: remote
            .pr
            .as_ref()
            .map(|pr| (pr.id, pr.number, pr.node.clone())),
    })
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Link {
    pub id: String,
    pub action: Action,
    pub target: Request,
    pub repository: Repository,
    pub branch: String,
    pub head: String,
    prior: Option<String>,
    request: String,
    preview: String,
    remote_head: Option<String>,
    pull: Option<(u64, u64, String)>,
    destination: String,
}

fn pending(history: &[Record], repo: &Repository, task: &str) -> bool {
    let mut seen = std::collections::HashSet::new();
    history.iter().rev().any(|r| {
        seen.insert(&r.target.task_id)
            && r.pending()
            && (repo.matches(r) || r.target.task_id == task)
    })
}

fn available(history: &[Record], approval: &Approval) -> Result<()> {
    ensure!(
        !pending(history, &approval.repo, &approval.target.task_id),
        Pending
    );
    ensure!(
        history.len() < 4096
            && pull::latest(history, &approval.target.task_id).map(|r| &r.id)
                == approval.prior.as_ref(),
        "Refresh operation history."
    );
    Ok(())
}

pub(crate) struct Reservation {
    lock: DeliveryLock,
    approval: std::sync::Arc<Approval>,
    link: Link,
}

pub(crate) fn reserve(app: &Application, approval: Approval, id: Uuid) -> Result<Reservation> {
    let lock = acquire(&app.paths.artifacts)?;
    ensure!(
        app.delivery_runner
            .lock()
            .is_ok_and(|active| active.is_none()),
        Pending
    );
    let history = reconcile::verified(app)?;
    available(&history, &approval)?;
    let link = approval.link(id)?;
    link.validate()?;
    ensure!(
        !history.iter().any(|r| r.id.eq_ignore_ascii_case(&link.id))
            && serde_json::to_vec(&link)?.len() <= 6144,
        "Invalid operation reservation."
    );
    Ok(Reservation {
        lock,
        approval: std::sync::Arc::new(approval),
        link,
    })
}

impl Reservation {
    // Run the returned check in the receipt transaction. The worker owns the reservation.
    pub fn admission(&self) -> impl FnOnce(&Connection, &dyn Policy) -> Result<Link> + 'static {
        let approval = self.approval.clone();
        let link = self.link.clone();
        move |db, policy| {
            policy.available(db, &link.repository, None)?;
            approval.check_source(db, policy)?;
            Ok(link)
        }
    }

    pub fn link(&self) -> &Link {
        &self.link
    }

    pub fn execute(self, app: &Application, worker: &dyn Worker) -> Result<Outcome> {
        // The committed receipt now excludes competing work during live review.
        drop(self.lock);
        let execution = Execution {
            approval: &self.approval,
            link: &self.link,
            worker,
        };
        let command = self.approval.command(self.link.id.clone());
        pull::run(app, command, Some(execution)).map(|(_, outcome)| outcome)
    }
}

impl Approval {
    fn check_source(&self, db: &Connection, policy: &dyn Policy) -> Result<()> {
        workspace::cleanup::require_live(db, &self.target.task_id)?;
        ensure!(
            workspace::reservation::input(db, &self.target.task_id)?.is_none(),
            "Review selected input on the Mac."
        );
        let evidence = policy.evidence(db, &self.target)?;
        ensure!(json_hash(&evidence)? == self.evidence && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_branch_owners o
             JOIN delivery_repositories d ON d.project_id=?1 AND d.registration=?2 AND d.repository=?3
             WHERE o.task_id=?4 AND o.attempt_id=?5 AND o.generation=?6 AND o.head=?7 AND o.state='owned')",
            params![self.target.project_id, self.registration, self.repo.name, self.target.task_id,
                self.target.attempt_id, self.generation, self.projection.head], |r| r.get::<_,bool>(0))?,
            "The approved source changed.");
        Ok(())
    }
}

pub(super) struct Execution<'a> {
    approval: &'a Approval,
    link: &'a Link,
    pub worker: &'a dyn Worker,
}

impl Execution<'_> {
    pub fn validate(
        &self,
        app: &Application,
        history: &[Record],
        review: &pull::Review,
        inventory: Inventory,
    ) -> Result<()> {
        available(history, self.approval)?;
        let capability = if self.link.action == Action::Merge {
            Capability::Merge
        } else {
            Capability::Publish
        };
        let live = prepare(
            app,
            &self.link.target,
            review,
            inventory,
            capability,
            self.worker,
            Some(self.link),
        )?;
        ensure!(
            live.link(Uuid::parse_str(&self.link.id)?)? == *self.link,
            "Review changed."
        );
        Ok(())
    }

    pub fn admit(&self, db: &Connection) -> Result<()> {
        self.worker
            .available(db, &self.link.repository, Some(self.link))?;
        self.approval.check_source(db, self.worker)
    }

    pub fn launch(
        &self,
        app: &Application,
        review: &pull::Review,
        stop: &AtomicBool,
        spawn: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        ensure!(
            self.worker.allowed()
                && merge::constrained(
                    &review.client,
                    &review.remote,
                    &review.local,
                    self.link.action == Action::Merge
                )? == self.approval.policy
                && preview::local(app, &self.link.target)?.key == review.local.key,
            "The reviewed destination changed."
        );
        self.worker.handoff(&mut |db| {
            publication::combined::current(db, &self.link.target.attempt_id, None)?;
            journal::require_available(db, &review.local.repo.identity, &self.link.target.task_id)?;
            self.admit(db)?;
            ensure!(
                !stop.load(std::sync::atomic::Ordering::Acquire)
                    && !app.is_draining()
                    && std::time::Instant::now() < self.worker.deadline(),
                "Stopped."
            );
            spawn()
        })
    }

    pub fn outcome(&self, record: &Record) -> Result<Outcome> {
        self.link.outcome(record)
    }
}

impl Link {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            Uuid::parse_str(&self.id)
                .is_ok_and(|id| id.get_version_num() == 4 && id.to_string() == self.id)
                && target_ok(&self.target)
                && hash(&self.target.candidate_hash)
                && operation(&self.target.snapshot_id)
                && hash(&self.preview)
                && hash(&self.request)
                && hash(&self.destination)
                && oid(&self.head)
                && self.branch == workspace::branch::task_name(&self.target.task_id)
                && valid_repository(&self.repository.name)
                && self.repository.id > 0
                && !self.repository.node.is_empty()
                && self.prior.as_deref().is_none_or(operation)
                && (self.action == Action::Push || self.prior.is_some())
                && self.pull.is_some() == matches!(self.action, Action::Update | Action::Merge)
                && self
                    .pull
                    .as_ref()
                    .is_none_or(|(id, n, node)| *id > 0 && *n > 0 && !node.is_empty())
                && match self.action {
                    Action::Push => self.remote_head.is_none(),
                    Action::Update => self
                        .remote_head
                        .as_deref()
                        .is_some_and(|head| oid(head) && head != self.head),
                    Action::Open | Action::Merge => self.remote_head.as_ref() == Some(&self.head),
                },
            "Incomplete reservation."
        );
        Ok(())
    }

    fn matches(&self, r: &Record, refresh: bool) -> Result<bool> {
        let destination = json_hash(&(
            &r.registration,
            &r.generation,
            &r.target_branch,
            &r.base,
            // Approval requires the target at base. A later observation may see it advance.
            if refresh { &r.base } else { &r.target_head },
            &r.actor,
            r.actor_id,
            &r.visibility,
            &r.text_hash,
        ))?;
        Ok(r.selected_input.is_none()
            && r.target == self.target
            && r.branch == self.branch
            && r.head == self.head
            && r.repository == self.repository.name
            && r.repo_id == self.repository.id
            && r.repo_node == self.repository.node
            && self.destination == destination
            && self.pull.as_ref().is_none_or(|(id, number, node)| {
                r.pr_id == Some(*id)
                    && r.number == Some(*number)
                    && r.pr_node.as_ref() == Some(node)
            }))
    }

    fn outcome(&self, r: &Record) -> Result<Outcome> {
        ensure!(
            r.id == self.id
                && r.prior == self.prior
                && r.request == self.request
                && r.preview == self.preview
                && r.action == self.action.command()
                && r.method.as_deref() == (self.action == Action::Merge).then_some("merge")
                && self.matches(r, false)?
                && r.hook_session.is_none()
                && (!r.pending()
                    || r.published == self.remote_head
                        && matches!(
                            (self.action, r.state.as_str()),
                            (Action::Push, "pushing")
                                | (Action::Update, "updating")
                                | (Action::Open, "creating")
                                | (Action::Merge, "merging" | "queued")
                        )),
            "Publication identity changed."
        );
        Ok(match (self.action, r.state.as_str()) {
            (Action::Push | Action::Update, "failed") if r.published == self.remote_head => {
                Outcome::Refused
            }
            (Action::Open, "pushed") if r.pr_id.is_none() && r.published == self.remote_head => {
                Outcome::Refused
            }
            (Action::Merge, "open" | "failed") if r.published == self.remote_head => {
                Outcome::Refused
            }
            _ => self.effect(r),
        })
    }

    // Only the direct successor can settle this pending operation after a restart.
    pub(super) fn refresh_outcome(&self, record: &Record, next: &Record) -> Result<Outcome> {
        if next.prior.as_ref() != Some(&record.id)
            || next.action != "refresh"
            || !hash(&next.request)
            || !hash(&next.preview)
        {
            return Ok(Outcome::Unknown);
        }
        self.observed_outcome(record, next)
    }

    pub(super) fn observed_outcome(&self, record: &Record, next: &Record) -> Result<Outcome> {
        if record.pending()
            && self.outcome(record)? == Outcome::Unknown
            && self.matches(next, true)?
            && record
                .repository_identity
                .as_ref()
                .is_none_or(|id| next.repository_identity.as_ref() == Some(id))
            && record.pr_id.is_none_or(|id| {
                next.pr_id == Some(id)
                    && record.number == next.number
                    && record.pr_node == next.pr_node
            })
        {
            if record.pr_id.is_some()
                && record.number.is_some()
                && record.pr_node.is_some()
                && next.published.as_ref() == Some(&self.head)
            {
                // A later verified merge proves creation without implying merge approval.
                match (self.action, next.state.as_str(), &next.integration) {
                    (Action::Open | Action::Update, "closed", None) => return Ok(Outcome::Applied),
                    (Action::Merge, "closed", None) => return Ok(Outcome::Refused),
                    (Action::Open, "merged", Some(proof)) if proof.valid(next) => {
                        return Ok(Outcome::Applied)
                    }
                    _ => {}
                }
            }
            return Ok(self.effect(next));
        }
        Ok(Outcome::Unknown)
    }

    fn effect(&self, r: &Record) -> Outcome {
        let confirmed = r.published.as_ref() == Some(&self.head)
            && match self.action {
                Action::Push => r.state == "pushed" && r.pr_id.is_none(),
                Action::Open | Action::Update => {
                    r.state == "open"
                        && r.pr_id.is_some()
                        && r.number.is_some()
                        && r.pr_node.is_some()
                }
                Action::Merge => {
                    r.state == "merged"
                        && r.integration.as_ref().is_some_and(|proof| {
                            proof.valid(r) && proof.method == "merge" && proof.parent == r.base
                        })
                }
            };
        if confirmed {
            Outcome::Applied
        } else {
            Outcome::Unknown
        }
    }
}

// No reconciliation writes, network observation or retries on a status lookup.
pub(crate) fn recover(app: &Application, link: &Link, previous_boot: bool) -> Result<Outcome> {
    let _lock = acquire(&app.paths.artifacts)?;
    let history = reconcile::verified(app)?;
    link.validate()?;
    let Some(record) = history.iter().find(|r| r.id.eq_ignore_ascii_case(&link.id)) else {
        return Ok(
            if previous_boot
                && pull::latest(&history, &link.target.task_id).map(|r| &r.id)
                    == link.prior.as_ref()
                && !history.iter().any(|r| r.request == link.request)
                && !pending(&history, &link.repository, &link.target.task_id)
            {
                Outcome::Refused
            } else {
                Outcome::Unknown
            },
        );
    };
    if record.pending() {
        if let Some(next) = history.iter().find(|r| {
            r.prior.as_ref() == Some(&record.id) && r.target.task_id == record.target.task_id
        }) {
            return link.refresh_outcome(record, next);
        }
    }
    link.outcome(record)
}
