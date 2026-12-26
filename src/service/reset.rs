use super::inventory::{self, Listing};
use super::reset_state::{Database, Identity};
use super::*;
use anyhow::ensure;
use serde_json::{json, Value};

const PREVIEW_LIMIT: Duration = Duration::from_secs(20);
const RESPONSE_LIMIT: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Selection {
    Default,
    Explicit,
}

pub(crate) struct Switch<'a> {
    pub destination: &'a Path,
    pub create: bool,
    pub selection: Selection,
    pub confirm: Option<&'a str>,
    pub journals: Option<(&'a str, &'a str)>,
}

#[derive(Serialize)]
struct Workspace {
    identity: Option<Identity>,
    bytes: Option<u64>,
    #[serde(flatten)]
    host: Host,
    generation: Option<String>,
    revision: Option<u64>,
    desired_running: bool,
    login_enabled: bool,
    manifest_sha256: Option<String>,
    #[serde(flatten)]
    journal: Journal,
    database: Database,
    #[serde(flatten)]
    backups: inventory::Backups,
    held_reason: Option<&'static str>,
    #[serde(skip)]
    evidence: Option<shutdown::Observation>,
    #[serde(skip)]
    catalog: Option<String>,
    #[serde(skip)]
    ownership_ready: bool,
    #[serde(skip)]
    _lifecycle: Option<AdvisoryLock>,
}

#[derive(Serialize)]
struct Host {
    service_state: &'static str,
    boot_id: Option<String>,
    instance_sha256: Option<String>,
    #[serde(skip)]
    _owner: Option<AdvisoryLock>,
    #[serde(skip)]
    _instance: Option<InstanceLock>,
}

#[derive(Serialize)]
pub(super) struct Journal {
    pending_sha256: Option<String>,
    forms_sha256: Option<String>,
    form_count: Option<usize>,
    #[serde(skip)]
    stamps: [Option<reset_state::Stamp>; 2],
    #[serde(skip)]
    _lock: Option<AdvisoryLock>,
}

struct Preview<'a> {
    current: &'a InstancePaths,
    target: &'a InstancePaths,
    default: &'a Path,
    source: &'a Workspace,
    destination: &'a Workspace,
    folders: Listing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Keep,
    Return,
    ReviewDelete,
    Delete,
    Retry,
    Recover,
    Cancel,
    ClearPasses,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Draining,
    Stopped,
    Published,
    Restarting,
    RestoringLogin,
    DeleteReview,
    Cleaning,
    Complete,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    path: PathBuf,
    folder: Option<Identity>,
    database: Option<Identity>,
    generation: Option<String>,
    revision: Option<u64>,
    boot: Option<String>,
    nonce: Option<String>,
    pending: Option<String>,
    forms: Option<String>,
    seal: Option<String>,
    catalog: Option<String>,
}

impl Binding {
    fn new(paths: &InstancePaths, workspace: &Workspace) -> Self {
        Self {
            path: paths.root.clone(),
            folder: workspace.identity,
            database: workspace.database.identity,
            generation: workspace.generation.clone(),
            revision: workspace.revision,
            boot: workspace.host.boot_id.clone(),
            nonce: workspace.evidence.as_ref().map(|e| e.nonce.clone()),
            pending: workspace.journal.pending_sha256.clone(),
            forms: workspace.journal.forms_sha256.clone(),
            seal: workspace.database.seal.clone(),
            catalog: workspace.catalog.clone(),
        }
    }

    fn check(&self, workspace: &Workspace, drained: bool) -> Result<()> {
        ensure!(
            self.folder == workspace.identity
                && self.database == workspace.database.identity
                && self.generation == workspace.generation
                && self.boot == workspace.host.boot_id
                && self.nonce == workspace.evidence.as_ref().map(|e| e.nonce.clone())
                && self.pending == workspace.journal.pending_sha256
                && self.forms == workspace.journal.forms_sha256
                && self.catalog == workspace.catalog
                && self.revision == workspace.revision
                && (drained || self.seal == workspace.database.seal),
            "The folder, installation or saved work changed. Review both folders again."
        );
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Operation {
    // The writer owns unfinished effects even before a new target has a database.
    version: i64,
    // Older readers deny unknown fields but did not enforce the writer version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    required_close_version: Option<u8>,
    id: uuid::Uuid,
    action: Action,
    selection: Selection,
    create: bool,
    phase: Phase,
    source: Binding,
    target: Binding,
    default: PathBuf,
    selector: Option<Identity>,
    prepared: bool,
    published: bool,
    login_before: bool,
    restart_pending: bool,
    login_pending: bool,
    cleanup_pending: bool,
    plan: Option<removal::Plan>,
    reason: Option<String>,
    #[serde(skip)]
    replacement: Option<Result<Manifest, &'static str>>,
}

struct Session<'a> {
    home: &'a Path,
    current: &'a InstancePaths,
    file: PathBuf,
    runtime: Option<&'a tokio::runtime::Handle>,
}

fn available(reason: Option<&str>) -> Value {
    json!({"available": reason.is_none(), "reason": reason})
}

fn bounded(value: Value, deadline: Instant) -> Result<Value> {
    ensure!(
        serde_json::to_vec(&value)?.len() < RESPONSE_LIMIT,
        "Workspace review is too large."
    );
    ensure!(
        Instant::now() < deadline,
        "Workspace review timed out. Try again."
    );
    Ok(value)
}

pub(super) fn authorize_drain(
    home: &Path,
    paths: &InstancePaths,
    boot: &str,
    id: uuid::Uuid,
) -> Result<()> {
    let (file, selection) = if crate::config::default_root(home)? == paths.root {
        (
            shutdown::directory(home).join("default.json"),
            Selection::Default,
        )
    } else {
        (
            shutdown::record(home, paths, "selection.json")?,
            Selection::Explicit,
        )
    };
    let mut op: Operation =
        shutdown::read(home, &file)?.context("Missing workspace confirmation.")?;
    op.require_writer()?;
    ensure!(
        op.id == id
            && op.selection == selection
            && op.phase == Phase::Draining
            && op.source.path == paths.root
            && op.source.boot.as_deref() == Some(boot)
            && !op.published
            && op.reason.is_none(),
        "No matching confirmed workspace change."
    );
    op.reconcile(home)?;
    ensure!(!op.published, "The selection already changed.");
    let journal = read_journal(home, paths, false, false)?;
    ensure!(
        op.source.pending == journal.pending_sha256 && op.source.forms == journal.forms_sha256,
        "The saved requests changed before shutdown."
    );
    Ok(())
}

impl Switch<'_> {
    #[cfg(test)]
    pub(crate) fn run(&self, home: &Path, current: &InstancePaths) -> Result<Value> {
        self.execute(home, current, None, None, None)
    }

    pub(crate) fn execute(
        &self,
        home: &Path,
        current: &InstancePaths,
        action: Option<Action>,
        id: Option<uuid::Uuid>,
        runtime: Option<&tokio::runtime::Handle>,
    ) -> Result<Value> {
        let deadline = Instant::now() + PREVIEW_LIMIT;
        let action = action.unwrap_or(if self.create {
            Action::Keep
        } else {
            Action::Return
        });
        let continuing = matches!(action, Action::Delete | Action::Cancel | Action::Retry);
        ensure!(
            match action {
                Action::Recover => self.confirm.is_none(),
                Action::Delete | Action::Cancel | Action::Retry =>
                    id.is_some() && self.confirm.is_some(),
                Action::ReviewDelete => id.is_none() && self.create == self.confirm.is_some(),
                Action::ClearPasses | Action::Return => id.is_none() && !self.create,
                Action::Keep => id.is_none() && self.create,
            },
            "The workspace action, operation ID and confirmation do not match."
        );
        let instances = crate::config::instances_directory(home);
        check_chain(home, &instances)?;
        let target = self.target(&instances)?;
        ensure!(
            action != Action::ClearPasses || target.root != instances.join("Default"),
            "Use an unused managed UUID as the placeholder for clearing passes."
        );
        if !continuing && action != Action::Recover {
            ensure!(
                target.root != current.root
                    && !target.root.starts_with(&current.root)
                    && !current.root.starts_with(&target.root),
                "Choose two separate workspace folders."
            );
        }
        let recovery = shutdown::directory(home);
        let file = match self.selection {
            Selection::Default => recovery.join("default.json"),
            Selection::Explicit => shutdown::record(home, current, "selection.json")?,
        };
        let session = Session {
            home,
            current,
            file,
            runtime,
        };
        let writing = self.confirm.is_some() || action == Action::ReviewDelete;
        let mut previous = session.operation(self.selection)?;
        let _writer = if writing {
            create_owned_directories(home, &recovery)?;
            verify_metadata(&fs::symlink_metadata(&recovery)?, true, true)?;
            let lock = lock_existing(&recovery.join("switch.lock"), true)
                .context("Another workspace change is in progress.")?;
            previous = session.operation(self.selection)?;
            lock
        } else {
            None
        };
        if continuing || action == Action::Recover {
            if let Some(mut op) = previous.take() {
                ensure!(
                    (!continuing || op.phase != Phase::Complete)
                        && id.is_none_or(|id| id == op.id)
                        && (action == Action::Recover && id.is_none()
                            || op.target.path == target.root)
                        && (!continuing || op.create == self.create)
                        && (current.root == op.source.path
                            || (self.selection == Selection::Default
                                && action == Action::Recover
                                && current.root == op.target.path
                                && op.switches()
                                && crate::config::default_root(home)? == current.root)),
                    "This operation belongs to another selection. Review the current folder."
                );
                op.reconcile(home)?;
                op.review_restart(home);
                if op.phase == Phase::Cleaning {
                    if let Some(plan) = &mut op.plan {
                        if let Err(error) = plan.observe_progress() {
                            op.reason = Some(error.to_string().chars().take(512).collect());
                        }
                    }
                }
                if let Some(token) = self.confirm {
                    ensure!(
                        op.phase != Phase::Complete
                            && token == op.token(action == Action::Delete)?,
                        "This operation changed. Inspect recovery before trying again."
                    );
                    let journal = read_journal(home, current, false, false)?;
                    op.check_journals(self, &session, &journal)?;
                    drop(journal);
                    let result = op.resume(&session, action);
                    op.record_result(&session, result)?;
                }
                return op.response(&session, action, self.journals);
            }
            ensure!(
                action == Action::Recover && id.is_none(),
                "No matching workspace operation."
            );
        }
        let default = crate::config::default_root(home)?;
        ensure!(
            target.root != current.root,
            "Choose a different destination."
        );
        ensure!(
            self.selection == Selection::Explicit || current.root == default,
            "The default workspace changed. Reopen AgentPane and review it again."
        );
        let create = self.create
            || action == Action::ClearPasses
            || (action == Action::Recover && !target.root.try_exists()?);
        // Discovery runs before first setup. An existing operation was handled above.
        // Only a read-only check may observe an absent, unused source as empty.
        let before_setup = action == Action::Recover && !current.root.try_exists()?;
        let source = inspect(home, current, before_setup, writing, deadline)?;
        ensure!(
            !before_setup || source.held_reason.is_none(),
            "The selected folder is missing but still has recovery data."
        );
        let destination = inspect(home, &target, create, writing, deadline)?;
        self.check_journals(&source.journal)?;
        let folders = inventory::known_folders(&instances, &current.root, deadline)?;
        let selector = selector_identity(&instances)?;
        let token = hash(&serde_json::to_vec(&(
            if action == Action::Recover {
                "agentpane-observe-v1"
            } else {
                "agentpane-switch-v1"
            },
            crate::store::CURRENT_SCHEMA_VERSION,
            self.selection,
            self.create,
            action == Action::ClearPasses,
            &default,
            selector,
            &current.root,
            &source,
            &source.evidence,
            &source.catalog,
            &target.root,
            &destination,
            &destination.evidence,
            &destination.catalog,
            &folders,
        ))?);
        let preview = Preview {
            current,
            target: &target,
            default: &default,
            source: &source,
            destination: &destination,
            folders,
        };
        if action == Action::Recover {
            // No switch was requested. Keep any inventory warnings without reporting a failed stop.
            let mut response = self.receipt(preview, &token, None);
            response["action"] = json!(action);
            response["actions"]["return"] = available(Some("Preview the retained folder first."));
            response["actions"]["keep"] = available(Some("Preview a new folder first."));
            return bounded(response, deadline);
        }
        let mut outstanding = previous.as_mut().filter(|op| op.phase != Phase::Complete);
        if let Some(op) = outstanding.as_deref_mut() {
            ensure!(
                op.selection == self.selection
                    && (op.source.path == current.root
                        || (self.selection == Selection::Default
                            && op.target.path == current.root)),
                "The pending operation belongs to a different workspace."
            );
            op.reconcile(home)?;
            op.review_restart(home);
        }
        let held = if outstanding.is_some() {
            Some("Finish or cancel the previous workspace change first.")
        } else if self.selection == Selection::Explicit
            && (current.root == default
                || (!self.create && action != Action::ClearPasses)
                || source.login_enabled)
        {
            Some("An explicit launch can only move to a new folder without changing the default or login.")
        } else if self.selection == Selection::Explicit && source.evidence.is_none() {
            Some("Use a compatible service to verify the explicitly selected folder first.")
        } else if (self.create || action == Action::ClearPasses)
            && source.database.identity.is_some()
            && source.evidence.is_none()
        {
            Some("No verified shutdown. Start and quit a compatible service first.")
        } else if action == Action::ClearPasses && source.database.state != "compatible" {
            Some("Open this workspace with a compatible version before clearing passes.")
        } else if !create
            && (destination.host.service_state != "offline"
                || destination.login_enabled
                || destination.desired_running)
        {
            Some("Quit the destination service and resolve its login settings first.")
        } else if !create
            && destination.database.state == "incompatible"
            && action != Action::ReviewDelete
        {
            Some("Use the compatible version to reopen this retained workspace.")
        } else if action == Action::ReviewDelete && !self.create {
            destination.held_reason
        } else if action == Action::Return && verify_return(home, &target, &destination).is_err() {
            Some("Update the retained installation with this app, then start and quit it before returning.")
        } else {
            source.held_reason.or(destination.held_reason)
        };
        let mut response = self.receipt(preview, &token, held);
        response["action"] = json!(action);
        let reviewed = if self.create { &source } else { &destination };
        let deletion_hold = reviewed.deletion_hold().or_else(|| {
            (self.selection == Selection::Explicit
                || outstanding.is_some()
                || (!self.create
                    && (destination.login_enabled
                        || destination.desired_running
                        || destination.host.service_state != "offline")))
                .then_some("Keep this folder until its service and selection can be verified.")
        });
        response["actions"]["review_delete"] = available(deletion_hold);
        if action == Action::ClearPasses {
            response["actions"]["clear_passes"] = available(held);
            response["actions"]["return"] = available(Some("This action only clears passes."));
        }
        if let Some(op) = outstanding {
            response["recovery"] = op.recovery();
            response["operation_id"] = json!(op.id);
            response["confirmation"] = json!(op.token(false)?);
            response["actions"]["retry"] = available(op.retry_hold());
        }
        let response = bounded(response, deadline)?;
        if !writing {
            return Ok(response);
        }
        if let Some(confirmed) = self.confirm {
            ensure!(
                token == confirmed,
                "The workspace or its saved work changed. Review it again."
            );
        }
        if let Some(reason) = held {
            bail!("{reason}");
        }
        if action == Action::ReviewDelete {
            if let Some(reason) = deletion_hold {
                bail!("{reason}");
            }
        }
        ensure!(
            crate::config::default_root(home)? == default
                && selector_identity(&instances)? == selector
                && root_identity(&current.root, false)? == source.identity
                && root_identity(&target.root, create)? == destination.identity,
            "The selected workspace changed. Review it again."
        );
        source.journal.recheck(home, current)?;
        destination.journal.recheck(home, &target)?;
        let active = source.host.service_state == "active";
        let source_revision = source.revision;
        let retained = action == Action::ReviewDelete && !self.create;
        let mut op = Operation {
            version: crate::store::CURRENT_SCHEMA_VERSION,
            required_close_version: Some(shutdown::CLOSE_VERSION),
            id: uuid::Uuid::new_v4(),
            action,
            selection: self.selection,
            create: self.create,
            source: Binding::new(current, &source),
            target: Binding::new(&target, &destination),
            phase: if active && !retained {
                Phase::Draining
            } else {
                Phase::Stopped
            },
            default,
            selector,
            prepared: false,
            published: retained,
            login_before: source.login_enabled,
            restart_pending: !retained
                && (active
                    || source.desired_running
                    || source.login_enabled
                    || (source.generation.is_some() && action != Action::ClearPasses)),
            login_pending: !retained && source.login_enabled && action != Action::ClearPasses,
            cleanup_pending: false,
            plan: None,
            reason: None,
            replacement: None,
        };
        if op.phase == Phase::Draining && source.desired_running {
            op.source.revision = Some(
                source
                    .revision
                    .and_then(|v| v.checked_add(1))
                    .context("Service intent revision exhausted.")?,
            );
        }
        op.save(&session)?;
        drop(destination);
        drop(source);
        let result = if op.phase == Phase::Draining {
            session
                .drain(&op, source_revision)
                .and_then(|()| op.advance(&session))
        } else {
            op.advance(&session)
        };
        op.record_result(&session, result)?;
        let mut receipt = op.response(&session, action, self.journals)?;
        // Completed switches acknowledge the reviewed preview. Unfinished operations
        // need the current phase token for a separate retry or cancellation.
        if op.phase == Phase::Complete && matches!(action, Action::Keep | Action::Return) {
            receipt["confirmation"] = json!(token);
        }
        Ok(receipt)
    }

    fn check_journals(&self, journal: &Journal) -> Result<()> {
        if let Some((pending, forms)) = self.journals {
            ensure!(
                journal.pending_sha256.as_deref().unwrap_or("absent") == pending
                    && journal.forms_sha256.as_deref().unwrap_or("absent") == forms,
                "The saved request or drafts changed. Review them again."
            );
        }
        Ok(())
    }

    fn receipt(&self, preview: Preview<'_>, token: &str, held: Option<&str>) -> Value {
        let phase = if held.is_some() { "held" } else { "preview" };
        let mut warnings = vec![
            "Kept folders and backups may contain old chats. This version cannot open older databases.",
            "Older backups in other locations may also contain chats. Check those locations separately.",
            "No independent machine passes qualify for transfer. Project and session permissions stay with the old folder.",
            "Confirming a change may stop tasks and checks. Stopped work stays stopped if you cancel.",
        ];
        if !self.create {
            warnings.push("Restarting this folder may resume approved work and use credits.");
        }
        json!({
            "version": 1, "action": if self.create { "keep" } else { "return" },
            "selection": self.selection, "phase": phase, "operation_id": null,
            "instance_key": preview.current.root_key(), "destination_key": preview.target.root_key(),
            "source": preview.current.root, "destination": preview.target.root,
            "default_root": preview.default, "selected_root": preview.current.root,
            "selected": false, "confirmation": token,
            "pending": preview.source.journal.pending_sha256.is_some(),
            "destination_pending": preview.destination.journal.pending_sha256.is_some(),
            "source_inventory": preview.source, "destination_inventory": preview.destination,
            "known_folders": preview.folders,
            "actions": {
                "keep": available(if !self.create { Some("Choose a new folder first.") } else { held }),
                "return": available(if self.create { Some("Choose a kept folder first.") } else { held }),
                "review_delete": available(Some("AgentPane has not verified shutdown and ownership.")),
                "delete": available(Some("Review the exact files and confirm deletion separately.")),
                "retry": available(Some("There is no verified operation to finish.")),
                "clear_passes": available(Some("Preview clearing passes separately."))
            },
            "warnings": warnings,
            "retained": ["Old workspace and journals", "Appearance, icon and saved teams",
                "Signed withdrawals", "Existing backups"],
            "exclusions": ["Original projects and commits", "Shared Git data", "CLI sign-ins and history",
                "Borrowed folders and files of unknown origin"],
            "recovery": null, "deletion": null
        })
    }

    fn target(&self, instances: &Path) -> Result<InstancePaths> {
        let name = self
            .destination
            .file_name()
            .and_then(|s| s.to_str())
            .context("Missing workspace name")?;
        if self.create || self.destination != instances.join("Default") {
            let id =
                uuid::Uuid::parse_str(name).context("Choose a workspace managed by this app.")?;
            ensure!(
                self.destination == instances.join(id.to_string()),
                "Choose a workspace managed by this app."
            );
        }
        let target = InstancePaths::for_workspace_review(self.destination)?;
        ensure!(
            target.root == self.destination,
            "The destination folder changed. Review it again."
        );
        Ok(target)
    }
}

impl Workspace {
    fn deletion_hold(&self) -> Option<&'static str> {
        self.held_reason.or_else(|| {
            if !self.evidence.as_ref().is_some_and(|e| e.created) {
                Some("No recorded app creation for this database. Keep it.")
            } else if self.database.summary.as_ref().is_some_and(|s| s.unresolved) {
                Some("Resolve pending work, including checkout delivery, before deletion.")
            } else if self.database.summary.as_ref().is_some_and(|s| s.parked) {
                Some("Keep this database with its retained workspaces, branches and pull requests.")
            } else if self.host.service_state != "active" && !self.ownership_ready {
                Some("Cannot verify ownership and completed checkout delivery. Keep the folder.")
            } else if self.bytes.is_none()
                || self.backups.backups.truncated
                || self.backups.backup_directories.truncated
                || self
                    .database
                    .summary
                    .as_ref()
                    .is_some_and(|s| s.items.truncated)
            {
                Some("The inventory is incomplete. Keep this folder.")
            } else {
                None
            }
        })
    }

    fn stopped(&self, prepared: Option<&Binding>) -> Result<()> {
        ensure!(
            self.host.service_state == "offline" && self.host._instance.is_some(),
            "The service still owns this folder. Wait for verified shutdown."
        );
        if let Some(reason) = self.held_reason {
            bail!("{reason}");
        }
        // A prepared destination can exist before its first launch. This
        // exception is limited to that exact image and never applies to a source.
        let unstarted = prepared.is_some_and(|binding| {
            binding.boot.is_none()
                && binding.nonce.is_none()
                && self.host.instance_sha256.is_none()
                && self.database.state == "compatible"
                && binding.database == self.database.identity
                && binding.seal.is_some()
                && binding.seal == self.database.seal
        });
        ensure!(
            self.database.state == "empty" || self.evidence.is_some() || unstarted,
            "No shutdown evidence. Start and quit this folder with a compatible service first."
        );
        Ok(())
    }
}

impl Session<'_> {
    fn operation(&self, selection: Selection) -> Result<Option<Operation>> {
        let Some(op) = shutdown::read::<Operation>(self.home, &self.file)? else {
            return Ok(None);
        };
        ensure!(
            op.selection == selection
                && (selection == Selection::Default || op.source.path == self.current.root),
            "This recovery record belongs to a different workspace."
        );
        if op.phase == Phase::Complete {
            ensure!(
                !op.restart_pending
                    && !op.login_pending
                    && !op.cleanup_pending
                    && op.required_close_version.is_none(),
                "The completed workspace change has outstanding effects."
            );
            if matches!(op.version, 1..=5) {
                return Ok(None);
            }
        }
        op.require_writer()?;
        Ok(Some(op))
    }

    fn offline(&self, paths: &InstancePaths) -> Result<Option<String>> {
        if let Some(runtime) = self.runtime {
            runtime.block_on(async {
                tokio::time::timeout(
                    Duration::from_secs(3),
                    control::check_desktop_offline(&paths.control_socket),
                )
                .await?
            })?;
            if let Some(host) = shutdown::observation(self.home, paths)? {
                ensure!(
                    host.owner_exited(&crate::recovery::process_inventory()?),
                    "The previous service process has not exited. Wait before switching."
                );
            }
        }
        check_stopped_job(self.home, paths)
    }

    fn drain(&self, op: &Operation, revision: Option<u64>) -> Result<()> {
        op.require_writer()?;
        let boot = op
            .source
            .boot
            .as_deref()
            .context("Missing running service identity.")?;
        let key = self.current.root_key();
        let runtime = self
            .runtime
            .context("A running service requires an online drain.")?;
        let deadline = Instant::now() + Duration::from_secs(45);
        let reply = runtime
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(15), async {
                    let mut connection = control::ControlConnection::connect_desktop(
                        &self.current.control_socket,
                        &key,
                        boot,
                    )
                    .await?;
                    connection
                        .request(&ControlRequest::DrainWorkspace {
                            operation_id: op.id,
                            instance_key: key.clone(),
                            boot_id: boot.to_owned(),
                            generation: op.source.generation.clone(),
                            revision,
                        })
                        .await
                })
                .await
            })
            .context("The service did not acknowledge shutdown. Inspect recovery.")??;
        ensure!(
            reply.ok
                && reply.result["instance_key"] == key
                && reply.result["boot_id"] == boot
                && reply.result["draining"] == true,
            "The service could not confirm this drain."
        );
        while Instant::now() < deadline {
            if let Some(owner) = InstanceLock::try_acquire(self.current)? {
                drop(owner);
                let host = shutdown::observation(self.home, self.current)?
                    .context("Missing shutdown record.")?;
                ensure!(
                    host.boot_id == boot
                        && host.verified_close()
                        && host.schema.map(i64::from) == Some(crate::store::CURRENT_SCHEMA_VERSION),
                    "The service relaunched or did not verify shutdown."
                );
                if !host.owner_exited(&crate::recovery::process_inventory()?) {
                    std::thread::sleep(Duration::from_millis(150));
                    continue;
                }
                let layout = Layout::in_home(
                    self.current,
                    self.home.to_owned(),
                    fs::metadata(self.home)?.uid(),
                );
                if let Some(manifest) = layout.read_manifest()? {
                    if matches!(layout.loaded_job(&manifest)?, Some(LaunchJob::Active(_))) {
                        std::thread::sleep(Duration::from_millis(150));
                        continue;
                    }
                }
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        bail!("Shutdown was requested. The service still owns this workspace. Check recovery.")
    }
}

impl Operation {
    fn require_writer(&self) -> Result<()> {
        ensure!(
            self.version == crate::store::CURRENT_SCHEMA_VERSION
                && self.required_close_version
                    == (self.phase != Phase::Complete).then_some(shutdown::CLOSE_VERSION),
            "Finish the workspace change with the version of AgentPane that started it."
        );
        Ok(())
    }

    fn complete(&mut self) {
        self.phase = Phase::Complete;
        self.required_close_version = None;
    }

    fn check_journals(
        &self,
        request: &Switch<'_>,
        session: &Session<'_>,
        journal: &Journal,
    ) -> Result<()> {
        if self.create && self.published && session.current.root == self.source.path {
            if let Some(plan) = &self.plan {
                return plan.check_journals(
                    &journal_directory(session.home, session.current),
                    [
                        journal.pending_sha256.as_deref(),
                        journal.forms_sha256.as_deref(),
                    ],
                    [self.source.pending.as_deref(), self.source.forms.as_deref()],
                    request.journals,
                );
            }
        }
        request.check_journals(journal)
    }

    fn switches(&self) -> bool {
        self.action != Action::ClearPasses && (self.create || self.action == Action::Return)
    }

    fn save(&self, session: &Session<'_>) -> Result<()> {
        self.require_writer()?;
        shutdown::save(session.home, &session.file, self)
    }

    fn token(&self, deletion: bool) -> Result<String> {
        let token = hash(&serde_json::to_vec(&(
            "workspace-recovery-v1",
            deletion,
            self,
        ))?);
        match &self.replacement {
            Some(replacement) => Ok(hash(&serde_json::to_vec(&(token, replacement))?)),
            None => Ok(token),
        }
    }

    fn recovery(&self) -> Value {
        let reason = match &self.replacement {
            Some(Ok(_)) => Some("The selected service was reinstalled. Retry to use the verified replacement for the remaining steps."),
            Some(Err(reason)) => Some(*reason),
            None => self.reason.as_deref(),
        };
        json!({
            "operation_id": self.id, "phase": self.phase, "published": self.published, "create": self.create,
            "login_before": self.login_before, "restart_pending": self.restart_pending,
            "login_pending": self.login_pending, "cleanup_pending": self.cleanup_pending,
            "reason": reason
        })
    }

    fn retry_hold(&self) -> Option<&'static str> {
        if let Some(Err(reason)) = self.replacement.as_ref() {
            return Some(*reason);
        }
        match self.phase {
            Phase::Complete => Some("The operation is complete."),
            Phase::DeleteReview => Some("Confirm the reviewed files separately or cancel."),
            _ if self.plan.as_ref().is_some_and(|plan| !plan.can_resume()) => {
                Some("This earlier review lacks a saved request lock. Cancel and review again.")
            }
            _ => None,
        }
    }

    // A replacement is only an offer until Retry confirms its manifest.
    fn review_restart(&mut self, home: &Path) {
        if !self.published || (!self.restart_pending && !self.login_pending) {
            return;
        }
        let selected = if self.switches() {
            &self.target
        } else {
            &self.source
        };
        let candidate = (|| -> Result<Option<Manifest>> {
            let paths = InstancePaths::for_workspace_review(&selected.path)?;
            let layout = Layout::in_home(&paths, home.to_owned(), fs::metadata(home)?.uid());
            let Some(manifest) = layout.read_manifest()? else {
                ensure!(selected.generation.is_none(), "Installation missing.");
                return Ok(None);
            };
            verify_helper(&layout, &manifest)?;
            if selected.generation.as_ref() == Some(&manifest.generation) {
                return Ok(None);
            }
            ensure!(
                installation(&layout, false)?.0.as_ref() == Some(&manifest)
                    && root_identity(&paths.root, false)? == selected.folder,
                "The selected workspace or installation changed."
            );
            shutdown::preflight(&paths)?;
            if let Some(database) = selected.database {
                ensure!(
                    Identity::from(&fs::symlink_metadata(&paths.database)?) == database,
                    "The selected database changed."
                );
            }
            Ok(Some(manifest))
        })();
        self.replacement = match candidate {
            Ok(None) => None,
            Ok(Some(manifest)) => Some(Ok(manifest)),
            Err(_) => Some(Err(
                "Verify the selected folder and install this app's service there before retrying.",
            )),
        };
    }

    fn reconcile(&mut self, home: &Path) -> Result<()> {
        self.require_writer()?;
        let default = crate::config::default_root(home)?;
        let instances = crate::config::instances_directory(home);
        ensure!(
            self.source.path != self.target.path
                && self.target.path.parent() == Some(instances.as_path())
                && self.source.folder == root_identity(&self.source.path, false)?,
            "The original workspace identity changed."
        );
        if self.selection == Selection::Default && self.switches() && default == self.target.path {
            ensure!(
                self.prepared
                    && self.target.folder.is_some()
                    && root_identity(&self.target.path, false)? == self.target.folder,
                "The selected workspace was replaced."
            );
            if !self.published {
                ensure!(
                    self.phase != Phase::Complete,
                    "This workspace change is complete."
                );
                self.published = true;
                self.phase = Phase::Published;
                self.selector = selector_identity(&instances)?;
            }
        } else {
            ensure!(
                default == self.default
                    && (self.selection == Selection::Explicit
                        || !self.published
                        || !self.switches()),
                "The selected workspace changed outside this operation."
            );
        }
        ensure!(
            selector_identity(&instances)? == self.selector,
            "The workspace selector changed."
        );
        if self.published && self.switches() {
            ensure!(
                root_identity(&self.target.path, false)? == self.target.folder,
                "The selected folder changed."
            );
        }
        Ok(())
    }

    fn record_result(&mut self, session: &Session<'_>, result: Result<()>) -> Result<()> {
        if let Err(error) = result {
            self.reconcile(session.home)?;
            self.reason = Some(error.to_string().chars().take(512).collect());
            self.save(session)?;
        }
        Ok(())
    }

    fn response(
        &self,
        session: &Session<'_>,
        action: Action,
        journals: Option<(&str, &str)>,
    ) -> Result<Value> {
        let deadline = Instant::now() + PREVIEW_LIMIT;
        let home = session.home;
        let current = InstancePaths::for_workspace_review(&self.source.path)?;
        let target = InstancePaths::for_workspace_review(&self.target.path)?;
        let default = crate::config::default_root(home)?;
        let selected = self.published && self.switches();
        let selected_root = if selected {
            &target.root
        } else {
            &current.root
        };
        let source = inspect_for_recovery(home, &current, false, deadline)?;
        let destination =
            inspect_for_recovery(home, &target, !target.root.try_exists()?, deadline)?;
        let folders = inventory::known_folders(
            &crate::config::instances_directory(home),
            selected_root,
            deadline,
        )?;
        let request = Switch {
            destination: &target.root,
            selection: self.selection,
            create: self.create,
            confirm: None,
            journals,
        };
        if action == Action::Recover {
            let journal = if session.current.root == current.root {
                &source.journal
            } else {
                &destination.journal
            };
            self.check_journals(&request, session, journal)?;
        }
        let mut value = request.receipt(
            Preview {
                current: &current,
                target: &target,
                default: &default,
                source: &source,
                destination: &destination,
                folders,
            },
            &self.token(false)?,
            Some("Review the current operation first."),
        );
        value["selected"] = json!(selected);
        value["selected_root"] = json!(selected_root);
        value["operation_id"] = json!(self.id);
        value["action"] = json!(action);
        value["phase"] = if self.reason.is_some() && self.phase != Phase::Complete {
            json!("partial")
        } else {
            json!(self.phase)
        };
        value["recovery"] = self.recovery();
        value["actions"]["retry"] = available(self.retry_hold());
        if let Some(plan) = &self.plan {
            value["retained"] = json!([
                "Original projects and shared Git data",
                "Unlisted files and unverified saved requests or drafts",
                "Appearance, icon and saved teams",
                "Signed withdrawals"
            ]);
            let mut can_delete = self.phase == Phase::DeleteReview && self.reason.is_none();
            if can_delete && action == Action::Recover {
                let (paths, reviewed) = if self.create {
                    (&current, &source)
                } else {
                    (&target, &destination)
                };
                can_delete = reviewed.host.service_state == "offline"
                    && reviewed.deletion_hold().is_none()
                    && reviewed.evidence.as_ref().is_some_and(|e| {
                        removal::Plan::review(home, paths, e, &reviewed.journal, deadline)
                            .is_ok_and(|current| current == *plan)
                    });
                if !can_delete {
                    value["phase"] = json!("held");
                    value["actions"]["delete"] =
                        available(Some("The files changed. Cancel and review deletion again."));
                }
            }
            let confirm = can_delete.then(|| self.token(true)).transpose()?;
            if confirm.is_some() {
                value["actions"]["delete"] = available(None);
            }
            value["deletion"] = plan.receipt(confirm)?;
        }
        bounded(value, deadline)
    }

    fn resume(&mut self, session: &Session<'_>, action: Action) -> Result<()> {
        self.require_writer()?;
        ensure!(
            self.phase != Phase::Complete,
            "This workspace change is complete."
        );
        self.reason = None;
        match action {
            Action::Cancel => {
                if self.phase != Phase::Cleaning {
                    self.plan = None;
                }
                self.cleanup_pending = false;
                if !self.published {
                    self.restart_pending = false;
                    if self.login_pending {
                        self.set_login(session, &self.source, true)?;
                    }
                    self.login_pending = false;
                }
                self.reason = Some("Cancelled. Stopped work was not replayed. Any completed changes remain in place.".into());
                if !self.restart_pending && !self.login_pending {
                    self.complete();
                }
                self.save(session)
            }
            Action::Delete => {
                ensure!(
                    self.phase == Phase::DeleteReview && self.plan.is_some(),
                    "Review the exact ownership list before deletion."
                );
                self.advance(session)
            }
            Action::Retry => {
                if let Some(reason) = self.retry_hold() {
                    bail!("{reason}");
                }
                if let Some(Ok(manifest)) = self.replacement.take() {
                    let binding = if self.switches() {
                        &mut self.target
                    } else {
                        &mut self.source
                    };
                    binding.generation = Some(manifest.generation);
                    binding.revision = Some(manifest.revision);
                }
                if self.published && !(self.phase == Phase::Stopped && self.plan.is_none()) {
                    self.finish(session)
                } else {
                    self.advance(session)
                }
            }
            _ => bail!("Invalid recovery action."),
        }
    }

    fn advance(&mut self, session: &Session<'_>) -> Result<()> {
        let home = session.home;
        let current = InstancePaths::for_workspace_review(&self.source.path)?;
        let target = InstancePaths::for_workspace_review(&self.target.path)?;
        let retained = self.action == Action::ReviewDelete && !self.create;
        let from = if retained {
            None
        } else {
            session.offline(&current)?
        };
        let to = session.offline(&target)?;
        let deadline = Instant::now() + PREVIEW_LIMIT;
        let resuming_login = self.prepared && self.login_pending && !self.published;
        let mut source = review(home, &current, false, true, resuming_login, deadline)?;
        let destination = inspect(
            home,
            &target,
            (self.create && !self.prepared) || self.action == Action::ClearPasses,
            true,
            deadline,
        )?;
        self.reconcile(home)?;
        if resuming_login && self.source.revision != source.revision {
            let layout = Layout::in_home(&current, home.to_owned(), fs::metadata(home)?.uid());
            let manifest = layout
                .read_manifest()?
                .context("The source installation was removed.")?;
            let prior = self
                .source
                .revision
                .context("Missing prior login revision.")?;
            let (enabled, pending) = layout.login_state(&manifest)?;
            // Clearing run intent advances at most once. Login intent and
            // its observed file effect each advance the revision once.
            ensure!(
                !layout.pending.try_exists()?
                    && !manifest.desired_running
                    && manifest.revision > prior
                    && manifest.revision - prior <= 3
                    && (pending == Some(LoginOperation::Disable)
                        || (!enabled && pending.is_none())),
                "The original login preference changed outside this operation."
            );
            self.source.revision = Some(manifest.revision);
        }
        self.source
            .check(&source, self.phase == Phase::Draining || retained)?;
        self.target.check(&destination, false)?;
        if self.action == Action::Return {
            verify_return(home, &target, &destination)?;
        }
        // A saved operation may have been reviewed by an earlier service.
        ensure!(
            self.action != Action::Return
                || matches!(destination.database.state, "empty" | "compatible"),
            "Use the compatible version to reopen this retained workspace."
        );
        ensure!(
            self.action != Action::ClearPasses || source.database.state == "compatible",
            "Open this workspace with a compatible version before clearing passes."
        );
        ensure!(
            to == destination.manifest_sha256 && (retained || from == source.manifest_sha256),
            "The installed service changed. Review both folders."
        );
        if !retained {
            source.stopped(None)?;
            ensure!(
                source.login_enabled == self.login_before || (self.prepared && self.login_pending),
                "The login preference changed."
            );
        }
        if (!self.create || self.prepared) && self.action != Action::ClearPasses {
            destination.stopped((self.prepared && self.restart_pending).then_some(&self.target))?;
            ensure!(
                !destination.login_enabled && !destination.desired_running,
                "The other service is set to run. Keep this folder."
            );
        }
        source.journal.recheck(home, &current)?;
        destination.journal.recheck(home, &target)?;
        ensure!(
            Instant::now() < deadline,
            "The stopped inventory timed out."
        );
        self.source = Binding::new(&current, &source);
        if self.action == Action::ReviewDelete {
            let (paths, reviewed) = if retained {
                (&target, &destination)
            } else {
                (&current, &source)
            };
            if let Some(reason) = reviewed.deletion_hold() {
                bail!("{reason}");
            }
            let evidence = reviewed
                .evidence
                .as_ref()
                .context("No verified shutdown.")?;
            let plan = removal::Plan::review(home, paths, evidence, &reviewed.journal, deadline)?;
            if self.phase != Phase::DeleteReview && !self.cleanup_pending {
                self.plan = Some(plan);
                self.phase = Phase::DeleteReview;
                return self.save(session);
            }
            ensure!(
                self.plan.as_ref() == Some(&plan),
                "The files changed. Cancel and review deletion again."
            );
            self.cleanup_pending = true;
            self.phase = Phase::Stopped;
            self.save(session)?;
        }
        if self.action == Action::ClearPasses {
            clear_passes(home, &current, &mut source, deadline)?;
            self.source.catalog = Some(crate::catalog::settings_seal(&current.root)?);
            self.source.seal = reset_state::physical_database(&current, deadline)?.seal;
            self.published = true;
        } else if self.switches() {
            self.publish(session, &current, &target, &source, &destination)?;
        }
        self.phase = Phase::Published;
        self.save(session)?;
        drop(source);
        drop(destination);
        self.finish(session)
    }

    fn publish(
        &mut self,
        session: &Session<'_>,
        current: &InstancePaths,
        target: &InstancePaths,
        source: &Workspace,
        destination: &Workspace,
    ) -> Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        let home = session.home;
        let instances = crate::config::instances_directory(home);
        let created_owner = if self.create && !self.prepared {
            create_owned_directories(home, &instances)?;
            fs::DirBuilder::new().mode(0o700).create(&target.root)?;
            create_owned_directories(home, &target.runtime)?;
            sync_dir(&instances)?;
            self.target.folder = root_identity(&target.root, false)?;
            Some(InstanceLock::acquire(target)?)
        } else {
            None
        };
        if !self.prepared {
            create_owned_directories(home, &target.state)?;
            crate::catalog::carry_settings(&current.root, &target.root)?;
            self.target.catalog = Some(crate::catalog::settings_seal(&target.root)?);
            self.prepared = true;
        }
        self.phase = Phase::Stopped;
        self.save(session)?;
        if self.login_pending || source.desired_running {
            let layout = Layout::in_home(current, home.to_owned(), fs::metadata(home)?.uid());
            let mut manifest = layout
                .read_manifest()?
                .context("The service installation disappeared.")?;
            ensure!(
                self.source.generation.as_ref() == Some(&manifest.generation)
                    && self.source.revision == Some(manifest.revision),
                "Service intent changed."
            );
            layout.set_desired_running(&mut manifest, false)?;
            if self.login_pending {
                change_login(&layout, &mut manifest, false)?;
            }
            self.source.revision = Some(manifest.revision);
            self.save(session)?;
        }
        self.reconcile(home)?;
        ensure!(
            self.target.folder == root_identity(&target.root, false)?,
            "The new folder was replaced."
        );
        if let Some(owner) = &source.host._instance {
            owner.validate(current)?;
        }
        let target_owner = destination
            .host
            ._instance
            .as_ref()
            .or(created_owner.as_ref())
            .context("The destination is no longer locked.")?;
        target_owner.validate(target)?;
        let deadline = Instant::now() + PREVIEW_LIMIT;
        if self.restart_pending && self.target.database.is_none() {
            let db = ownership::initialize_target(home, target, target_owner, deadline)?;
            self.target.database = db.identity;
            self.target.seal = db.seal;
            self.save(session)?;
        }
        for (paths, binding) in [(current, &self.source), (target, &self.target)] {
            let database = reset_state::physical_database(paths, deadline)?;
            ensure!(
                database.identity == binding.database
                    && database.seal == binding.seal
                    && Some(crate::catalog::settings_seal(&paths.root)?) == binding.catalog,
                "Storage changed before publication. Keep the current selection."
            );
            if binding.nonce.is_some() {
                let observed =
                    shutdown::verify(home, paths, &database, binding.generation.as_deref(), false)?;
                ensure!(
                    Some(observed.nonce) == binding.nonce,
                    "The service started again before selection."
                );
            }
        }
        source.journal.recheck(home, current)?;
        destination.journal.recheck(home, target)?;
        if self.action == Action::Return {
            verify_return(home, target, destination)?;
        }
        if self.selection == Selection::Default {
            let selection = instances.join("current");
            if target.root == instances.join("Default") {
                remove_if_present(&selection)?;
            } else {
                let name = target.root.file_name().context("Missing workspace name")?;
                crate::config::atomic_write_mode(&selection, name.as_encoded_bytes(), Some(0o600))?;
            }
            self.selector = selector_identity(&instances)?;
        }
        self.published = true;
        self.phase = Phase::Published;
        self.save(session)
    }

    fn set_login(&self, session: &Session<'_>, binding: &Binding, enabled: bool) -> Result<()> {
        let paths = InstancePaths::for_workspace_review(&binding.path)?;
        let layout = Layout::in_home(
            &paths,
            session.home.to_owned(),
            fs::metadata(session.home)?.uid(),
        );
        let _lock = layout.lock()?;
        let mut manifest = layout
            .read_manifest()?
            .context("No installation for the login preference.")?;
        ensure!(
            binding.folder == root_identity(&paths.root, false)?
                && binding.generation.as_ref() == Some(&manifest.generation),
            "The login installation changed."
        );
        if !self.published && enabled && manifest.login_pending == Some(LoginOperation::Disable) {
            change_login(&layout, &mut manifest, false)?;
        }
        if self.published {
            verify_helper(&layout, &manifest)?;
        }
        change_login(&layout, &mut manifest, enabled)
    }

    fn finish(&mut self, session: &Session<'_>) -> Result<()> {
        self.reconcile(session.home)?;
        ensure!(self.published, "Selection is not committed.");
        if self.restart_pending {
            self.phase = Phase::Restarting;
            self.save(session)?;
            self.restart(session)?;
            self.restart_pending = false;
            self.save(session)?;
        }
        if self.login_pending {
            self.reconcile(session.home)?;
            self.phase = Phase::RestoringLogin;
            self.save(session)?;
            self.set_login(session, &self.target, true)?;
            self.login_pending = false;
            self.save(session)?;
        }
        if self.cleanup_pending {
            self.phase = Phase::Cleaning;
            self.save(session)?;
            self.clean(session)?;
            self.cleanup_pending = false;
        }
        self.complete();
        self.save(session)
    }

    fn restart(&mut self, session: &Session<'_>) -> Result<()> {
        self.require_writer()?;
        let runtime = session
            .runtime
            .context("Restart needs the installed service.")?;
        let selected = if self.switches() {
            &self.target
        } else {
            &self.source
        };
        let paths = InstancePaths::for_workspace_review(&selected.path)?;
        let mut observed = runtime.block_on(status(&paths))?;
        if observed.observed == "offline_or_unavailable" {
            let db = reset_state::physical_database(&paths, Instant::now() + PREVIEW_LIMIT)?;
            ensure!(
                db.identity == selected.database
                    && db.seal == selected.seal
                    && Some(crate::catalog::settings_seal(&paths.root)?) == selected.catalog,
                "Selected storage changed before restart. Check the selected service."
            );
            let journal = read_journal(session.home, &paths, false, false)?;
            ensure!(
                journal.pending_sha256 == selected.pending
                    && journal.forms_sha256 == selected.forms,
                "Saved work changed before restart. Check the selected service."
            );
        }
        if observed.installed {
            ensure!(
                observed.generation == selected.generation,
                "The selected service was replaced. Inspect recovery before restarting."
            );
        } else {
            ensure!(
                selected.generation.is_none(),
                "The selected installation was removed."
            );
            session.offline(&paths)?;
            install(&paths)?;
            observed = runtime.block_on(status(&paths))?;
        }
        let selected = if self.switches() {
            &mut self.target
        } else {
            &mut self.source
        };
        let digest = bundled_executable_sha256()?;
        ensure!(
            observed.installed
                && !observed.pending_installation
                && observed.installed_executable_sha256.as_ref() == Some(&digest),
            "The installed service changed. Check the selected folder before restarting."
        );
        let generation = observed
            .generation
            .clone()
            .context("Missing installed generation.")?;
        selected.generation = Some(generation.clone());
        self.save(session)?;
        if observed.observed == "running"
            && observed.desired_running
            && observed.incarnation.is_some()
        {
            confirm_start(&paths, observed)?;
            return Ok(());
        }
        ensure!(
            observed.observed == "offline_or_unavailable" && !observed.desired_running,
            "Startup is already pending or uncertain. Wait for the service before retrying."
        );
        self.reconcile(session.home)?;
        runtime.block_on(async {
            tokio::time::timeout(
                Duration::from_secs(60),
                start_bound(&paths, Some((generation, digest))),
            )
            .await?
        })?;
        Ok(())
    }

    fn clean(&mut self, session: &Session<'_>) -> Result<()> {
        let home = session.home;
        let binding = if self.create {
            &self.source
        } else {
            &self.target
        };
        let paths = InstancePaths::for_workspace_review(&binding.path)?;
        let manifest = session.offline(&paths)?;
        let layout = Layout::in_home(&paths, home.to_owned(), fs::metadata(home)?.uid());
        let _lifecycle = layout.lock()?;
        let owner = InstanceLock::acquire(&paths)?;
        let (installation, login) = installation(&layout, false)?;
        ensure!(
            !login
                && !installation.as_ref().is_some_and(|m| m.desired_running)
                && installation.as_ref().map(manifest_digest).transpose()? == manifest
                && installation.as_ref().map(|m| &m.generation) == binding.generation.as_ref()
                && root_identity(&paths.root, false)? == binding.folder,
            "The retained installation or folder changed."
        );
        let mut journal = read_journal(home, &paths, false, true)?;
        let menu = journal_directory(home, &paths);
        let ownership = shutdown::record(home, &paths, "ownership.json")?;
        let close = shutdown::record(home, &paths, "host.json")?;
        let evidence = || -> Result<_> {
            for extension in ["sqlite3-wal", "sqlite3-shm", "sqlite3-journal"] {
                ensure!(
                    reset_state::stamp(&paths.database.with_extension(extension))?.is_none(),
                    "A database sidecar appeared. Keep this folder."
                );
            }
            Ok([
                reset_state::stamp(&paths.database)?,
                reset_state::stamp(&paths.instance_file)?,
                reset_state::stamp(&ownership)?,
                reset_state::stamp(&close)?,
            ])
        };
        let stopped = evidence()?;
        let plan = self
            .plan
            .as_ref()
            .context("Missing confirmed cleanup inventory.")?;
        plan.check_journals(
            &menu,
            [
                journal.pending_sha256.as_deref(),
                journal.forms_sha256.as_deref(),
            ],
            [binding.pending.as_deref(), binding.forms.as_deref()],
            None,
        )?;
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            self.reconcile(home)?;
            ensure!(
                Instant::now() < deadline,
                "Cleanup paused. Review the remaining files."
            );
            owner.validate(&paths)?;
            let plan = self
                .plan
                .as_mut()
                .context("Missing confirmed cleanup inventory.")?;
            journal.recheck(home, &paths)?;
            plan.check_lock(journal.lock_identity(home, &paths)?)?;
            if !plan.prepare(home, &paths, deadline)? {
                break;
            }
            self.save(session)?;
            loop {
                self.reconcile(home)?;
                owner.validate(&paths)?;
                ensure!(
                    evidence()? == stopped,
                    "The stopped workspace or ownership record changed during cleanup."
                );
                let plan = self.plan.as_mut().context("Missing cleanup inventory.")?;
                plan.check_lock(journal.lock_identity(home, &paths)?)?;
                if plan.is_single_file() {
                    journal.recheck(home, &paths)?;
                }
                let removed = plan.remove_one(home, &paths, deadline)?;
                if removed == menu.join("pending.json") {
                    journal.pending_sha256 = None;
                    journal.stamps[0] = None;
                } else if removed == menu.join("forms.json") {
                    journal.forms_sha256 = None;
                    journal.stamps[1] = None;
                }
                if !plan.in_progress() {
                    break;
                }
            }
            self.save(session)?;
        }
        Ok(())
    }
}

pub(super) fn change_login(layout: &Layout, manifest: &mut Manifest, enabled: bool) -> Result<()> {
    let (actual, pending) = layout.login_state(manifest)?;
    if actual == enabled && pending.is_none() {
        return Ok(());
    }
    let operation = if enabled {
        LoginOperation::Enable
    } else {
        LoginOperation::Disable
    };
    layout.validate_files(manifest, false)?;
    layout.prepare_login(manifest, operation)?;
    layout.finish_login(manifest, operation)
}

fn clear_passes(
    home: &Path,
    paths: &InstancePaths,
    source: &mut Workspace,
    deadline: Instant,
) -> Result<()> {
    let evidence = source
        .evidence
        .take()
        .context("No verified close for clearing passes.")?;
    let stopped = read_owned_optional(&paths.instance_file, RECORD_LIMIT, false)?
        .context("Missing stopped instance.")?;
    crate::catalog::carry_settings(&paths.root, &paths.root)?;
    {
        let store = Store::open_current_writable(&paths.database)?;
        let mut connection = store.lock()?;
        let tx = connection.transaction()?;
        tx.execute_batch(
            "UPDATE capabilities SET status='unverified' WHERE status='supported';
             UPDATE first_use_bindings SET invalidated_at=datetime('now'),invalidation_reason='Safety passes cleared'
               WHERE invalidated_at IS NULL;
             UPDATE profile_admissions SET state='invalidated',state_reason='Safety passes cleared' WHERE state IN ('activated','pending');
             UPDATE provider_observations SET invalidated_at=datetime('now'),invalidation_reason='Safety passes cleared'
               WHERE kind='model_access' AND invalidated_at IS NULL;
             UPDATE trip_runtime_admissions SET state='failed',failure_reason='Safety passes cleared'
               WHERE state IN ('pending_approval','authorized','running','awaiting_publication','published');"
        )?;
        tx.commit()?;
    }
    shutdown::close(home, paths, evidence, &stopped, deadline)
}

fn selector_identity(instances: &Path) -> Result<Option<Identity>> {
    let selector = instances.join("current");
    match fs::symlink_metadata(selector) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        result => {
            let metadata = result?;
            verify_metadata(&metadata, false, true)?;
            ensure!(
                metadata.nlink() == 1,
                "The workspace selection has unexpected links."
            );
            Ok(Some(Identity::from(&metadata)))
        }
    }
}

pub(super) fn check_chain(home: &Path, path: &Path) -> Result<()> {
    let mut current = home.to_owned();
    for component in path.strip_prefix(home)?.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => verify_metadata(&metadata, true, false)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn root_identity(path: &Path, create: bool) -> Result<Option<Identity>> {
    let metadata = match fs::symlink_metadata(path) {
        Err(error) if create && error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    ensure!(
        !create,
        "This folder already exists. Review the workspace again."
    );
    verify_metadata(&metadata, true, true)?;
    ensure!(
        fs::canonicalize(path)? == path,
        "The workspace folder changed."
    );
    Ok(Some(Identity::from(&metadata)))
}

// A missing lock is only an observation during preview. Confirmation creates
// the normal locks and repeats the entire review under ownership.
fn lock_file(path: &Path, create: bool) -> Result<Option<File>> {
    let file = match OpenOptions::new()
        .read(true)
        .write(create)
        .create(create)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
    {
        Err(error) if !create && error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let file_info = file.metadata()?;
    verify_metadata(&file_info, false, true)?;
    ensure!(
        file_info.nlink() == 1
            && Identity::from(&file_info) == Identity::from(&fs::symlink_metadata(path)?),
        "The workspace lock changed."
    );
    Ok(Some(file))
}

pub(super) fn lock_existing(path: &Path, create: bool) -> Result<Option<AdvisoryLock>> {
    lock_file(path, create)?
        .map(|file| {
            file.try_lock_exclusive()?;
            Ok(AdvisoryLock(file))
        })
        .transpose()
}

pub(super) fn journal_directory(home: &Path, paths: &InstancePaths) -> PathBuf {
    home.join("Library/Application Support/AgentPane/Menu")
        .join(paths.root_key())
}

pub(super) fn journal_bytes(directory: &Path, name: &str) -> Result<Option<Vec<u8>>> {
    let path = directory.join(name);
    let bytes = read_optional(&path, 2 * 1024 * 1024)?;
    if bytes.is_some() {
        ensure!(
            fs::symlink_metadata(path)?.nlink() == 1,
            "The workspace request file has unexpected links."
        );
    }
    Ok(bytes)
}

impl Journal {
    fn stamps(directory: &Path) -> Result<[Option<reset_state::Stamp>; 2]> {
        Ok([
            reset_state::stamp(&directory.join("pending.json"))?,
            reset_state::stamp(&directory.join("forms.json"))?,
        ])
    }

    pub(super) fn lock_identity(&self, home: &Path, paths: &InstancePaths) -> Result<Identity> {
        let lock = self._lock.as_ref().context("Missing saved request lock.")?;
        let directory = journal_directory(home, paths);
        verify_directory_chain(home, &directory)?;
        verify_metadata(&fs::symlink_metadata(&directory)?, true, true)?;
        let menu = directory.parent().context("Missing Menu folder.")?;
        verify_metadata(&fs::symlink_metadata(menu)?, true, true)?;
        let metadata = fs::symlink_metadata(directory.join("requests.lock"))?;
        verify_metadata(&metadata, false, true)?;
        let identity = Identity::from(&metadata);
        ensure!(
            metadata.nlink() == 1 && identity == Identity::from(&lock.0.metadata()?),
            "The saved request lock changed. Review again."
        );
        ensure!(
            self.stamps == Self::stamps(&directory)?,
            "Saved work changed while locked. Review again."
        );
        Ok(identity)
    }

    pub(super) fn recheck(&self, home: &Path, paths: &InstancePaths) -> Result<()> {
        let directory = journal_directory(home, paths);
        self.lock_identity(home, paths)?;
        ensure!(
            journal_bytes(&directory, "pending.json")?
                .as_deref()
                .map(hash)
                == self.pending_sha256
                && journal_bytes(&directory, "forms.json")?
                    .as_deref()
                    .map(hash)
                    == self.forms_sha256,
            "The workspace or its saved work changed. Review it again."
        );
        Ok(())
    }
}

fn form_count(data: Option<&[u8]>) -> Option<usize> {
    let Some(data) = data else { return Some(0) };
    let file: Value = serde_json::from_slice(data).ok()?;
    let records = file["records"].as_array()?;
    ownership::forms_generation(&file)?;
    (records.len() <= 100).then_some(records.len())
}

fn observe_host(paths: &InstancePaths, create: bool, confirming: bool) -> Result<Host> {
    if !create {
        check_chain(&paths.root, &paths.runtime)?;
    }
    let mut active = false;
    let mut instance = None;
    let mut owner = None;
    if !create && confirming {
        create_owned_directories(&paths.root, &paths.runtime)?;
        instance = InstanceLock::try_acquire(paths)?;
        active = instance.is_none();
    } else if !create {
        if let Some(file) = lock_file(&paths.lock_file, false)? {
            match file.try_lock_exclusive() {
                Ok(()) => owner = Some(AdvisoryLock(file)),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => active = true,
                Err(error) => return Err(error.into()),
            }
        }
    }
    let record = read_owned_optional(&paths.instance_file, RECORD_LIMIT, false)?;
    let host = record
        .as_deref()
        .and_then(|data| serde_json::from_slice::<crate::server::InstanceRecord>(data).ok())
        .filter(|host| {
            host.data_dir == paths.root
                && host.control_socket == paths.control_socket
                && host.role_socket == paths.role_socket
                && uuid::Uuid::parse_str(&host.boot_id).is_ok()
        });
    let service_state = match (active, host.as_ref().map(|h| h.status.as_str())) {
        (true, Some("running")) => "active",
        (false, Some("stopped")) => "offline",
        (false, None) if record.is_none() => "offline",
        _ => "unknown",
    };
    Ok(Host {
        service_state,
        boot_id: host.map(|h| h.boot_id),
        instance_sha256: record.as_deref().map(hash),
        _owner: owner,
        _instance: instance,
    })
}

pub(super) fn read_journal(
    home: &Path,
    paths: &InstancePaths,
    create: bool,
    confirming: bool,
) -> Result<Journal> {
    let journals = home.join("Library/Application Support/AgentPane/Menu");
    let directory = journals.join(paths.root_key());
    if confirming {
        create_owned_directories(home, &directory)?;
    } else {
        check_chain(home, &directory)?;
    }
    for path in [&journals, &directory] {
        if path.try_exists()? {
            verify_metadata(&fs::symlink_metadata(path)?, true, true)?;
        }
    }
    let journal = lock_existing(&directory.join("requests.lock"), confirming)
        .context("Another window is saving a request.")?;
    let stamps = Journal::stamps(&directory)?;
    let pending = journal_bytes(&directory, "pending.json")?;
    let forms = journal_bytes(&directory, "forms.json")?;
    ensure!(
        stamps == Journal::stamps(&directory)?,
        "Saved work changed during review."
    );
    ensure!(
        !create || (pending.is_none() && forms.is_none()),
        "This workspace already has saved work."
    );
    Ok(Journal {
        stamps,
        pending_sha256: pending.as_deref().map(hash),
        forms_sha256: forms.as_deref().map(hash),
        form_count: form_count(forms.as_deref()),
        _lock: journal,
    })
}

fn inspect(
    home: &Path,
    paths: &InstancePaths,
    create: bool,
    confirming: bool,
    deadline: Instant,
) -> Result<Workspace> {
    review(home, paths, create, confirming, false, deadline)
}

fn inspect_for_recovery(
    home: &Path,
    paths: &InstancePaths,
    create: bool,
    deadline: Instant,
) -> Result<Workspace> {
    review(home, paths, create, false, true, deadline)
}

fn review(
    home: &Path,
    paths: &InstancePaths,
    create: bool,
    confirming: bool,
    recovering: bool,
    deadline: Instant,
) -> Result<Workspace> {
    let layout = Layout::in_home(paths, home.to_owned(), fs::metadata(home)?.uid());
    check_chain(home, &layout.directory)?;
    let lifecycle = if confirming {
        Some(layout.lock()?)
    } else {
        lock_existing(&layout.lifecycle, false)
            .context("Another service command is in progress.")?
    };
    let identity = root_identity(&paths.root, create)?;
    if paths.root.starts_with(home) && !create {
        verify_directory_chain(home, &paths.root)?;
    }
    let (manifest, login_enabled) = if recovering {
        let manifest = layout.read_manifest()?;
        let enabled = manifest
            .as_ref()
            .map(|m| layout.login_state(m))
            .transpose()?
            .is_some_and(|state| state.0);
        (manifest, enabled)
    } else {
        installation(&layout, create)?
    };
    let host = observe_host(paths, create, confirming)?;
    let journal = read_journal(home, paths, create, confirming)?;
    let database = Database::inspect(paths, deadline);
    let desired_running = manifest.as_ref().is_some_and(|m| m.desired_running);
    let active = host.service_state == "active";
    let evidence = if host.boot_id.is_some() {
        shutdown::verify(
            home,
            paths,
            &database,
            manifest.as_ref().map(|m| m.generation.as_str()),
            active,
        )
        .ok()
    } else {
        None
    };
    let catalog = if matches!(database.state, "empty" | "compatible" | "incompatible") {
        crate::catalog::settings_seal(&paths.root).ok()
    } else {
        None
    };
    let ownership_ready = !active
        && evidence
            .as_ref()
            .is_some_and(|e| ownership::load(home, paths, e).is_ok());
    let held_reason = if database.summary.as_ref().is_some_and(|s| s.external_hold) {
        Some("An earlier external workspace was retired without a verified exit. Keep this folder.")
    } else if database.summary.as_ref().is_some_and(|s| s.check_hold) {
        Some("Check descendants cannot be ruled out. After a verified computer restart, start and quit a compatible service.")
    } else if host.service_state == "unknown"
        || (evidence.is_none()
            && (host.instance_sha256.is_some()
                || manifest.is_some()
                || shutdown::observation(home, paths).map_or(true, |value| value.is_some())))
    {
        Some("No matching clean shutdown or bound host. Start and quit a compatible version of AgentPane first.")
    } else if catalog.is_none() {
        Some("Cannot verify storage or compatibility settings. Keep this folder.")
    } else if database.summary.is_none() && (active || evidence.is_none()) {
        Some("AgentPane cannot verify this database. Use a compatible service to check shutdown.")
    } else if evidence.is_none()
        && database
            .summary
            .as_ref()
            .is_some_and(|s| s.needs_shutdown())
    {
        Some("Finish active work and resolve recovery requests in this folder first.")
    } else {
        None
    };
    let bytes = if create {
        Some(0)
    } else {
        inventory::folder_bytes(&paths.root, deadline)
            .ok()
            .and_then(|bytes| bytes.checked_add(database.committed_wal_bytes?))
    };
    Ok(Workspace {
        identity,
        bytes,
        host,
        generation: manifest.as_ref().map(|m| m.generation.clone()),
        revision: manifest.as_ref().map(|m| m.revision),
        desired_running,
        login_enabled,
        manifest_sha256: manifest.as_ref().map(manifest_digest).transpose()?,
        journal,
        database,
        backups: inventory::backups(home, paths, deadline)?,
        held_reason,
        evidence,
        catalog,
        ownership_ready,
        _lifecycle: lifecycle,
    })
}

fn verify_helper(layout: &Layout, manifest: &Manifest) -> Result<()> {
    layout.validate_files(manifest, false)?;
    ensure!(
        manifest.files[0].hash == bundled_executable_sha256()?,
        "Update the installed service with this app before restarting."
    );
    Ok(())
}

fn verify_return(home: &Path, paths: &InstancePaths, workspace: &Workspace) -> Result<()> {
    let layout = Layout::in_home(paths, home.to_owned(), fs::metadata(home)?.uid());
    let (manifest, login) = installation(&layout, false)?;
    ensure!(
        !login && manifest.as_ref().map(manifest_digest).transpose()? == workspace.manifest_sha256,
        "The retained installation changed. Review it again."
    );
    if let Some(manifest) = manifest {
        verify_helper(&layout, &manifest)?;
    }
    Ok(())
}

fn installation(layout: &Layout, create: bool) -> Result<(Option<Manifest>, bool)> {
    if layout.pending.try_exists()?
        || publish_path(&layout.pending)?.try_exists()?
        || publish_path(&layout.login)?.try_exists()?
        || publish_path(&layout.manifest)?.try_exists()?
    {
        bail!("Finish installation or login changes first.");
    }
    let Some(manifest) = layout.read_manifest()? else {
        ensure!(
            layout.read_login()?.is_none(),
            "Finish login changes before switching folders."
        );
        return Ok((None, false));
    };
    ensure!(!create, "The new folder already has an installation.");
    let (login, pending) = layout.login_state(&manifest)?;
    ensure!(
        pending.is_none(),
        "Finish login changes before switching folders."
    );
    Ok((Some(manifest), login))
}

fn manifest_digest(manifest: &Manifest) -> Result<String> {
    Ok(hash(&serde_json::to_vec(manifest)?))
}

fn check_stopped_job(home: &Path, paths: &InstancePaths) -> Result<Option<String>> {
    let layout = Layout::in_home(paths, home.to_owned(), fs::metadata(home)?.uid());
    if let Some(manifest) = layout.read_manifest()? {
        ensure!(
            !matches!(layout.loaded_job(&manifest)?, Some(LaunchJob::Active(_))),
            "Stop the service in both folders before switching."
        );
        return Ok(Some(manifest_digest(&manifest)?));
    }
    Ok(None)
}
