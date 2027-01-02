use super::{
    native_workspace::{Location, MOVED},
    protection::{self, Launch, SessionMode},
    protocol::{Command, Profile},
    Refused,
};
use crate::{
    domain::{ExecutableFingerprint, Provider},
    operations::Application,
    providers,
    store::{json_hash, Store},
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    ffi::CStr,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use uuid::Uuid;

// The only build with direct evidence of normal interactive use and exact resume.
const CLAUDE_DIGEST: &str = "3d2258f595959d3fc8034b80c91dde095774637dbaddc791b21f5013c35e1763";
const SHELLS: [&str; 2] = ["/bin/zsh", "/bin/bash"];
const CHANGED_REVIEW: &str =
    "The program, environment or terms changed. Review them again before opening.";
const DISCLOSURES: [&str; 11] = [
    "This is your own terminal with your normal Mac account access. It can reach ordinary files outside the starting folder.",
    "It can change files and branches, run Git hooks, make commits and start jobs that keep running.",
    "Claude uses your own sign-in, settings, skills, hooks and permission choices. Sending may incur charges.",
    "Claude keeps its own conversation history. AgentPane does not record this terminal.",
    "Selected checkout lets managed tasks continue in separate worktrees, including local review commits. They share Git history with this folder. Other projects that overlap this folder or share its repository wait until the terminal closes.",
    "Choose folder pauses managed work in every project that contains the folder, sits inside it or shares its Git repository through a linked checkout until this terminal closes.",
    "With either choice, setup that copies live files or runs commands waits until this terminal closes. Target checkpoints, publication, merge, relinking and workspace cleanup wait too.",
    "A repository can have one open chat at a time.",
    "AgentPane data, backups and controls stay protected. Nothing typed here approves a task or an AgentPane request.",
    "Programs that start their own macOS sandbox may not run here. Programs that run as another user cannot receive input.",
    "Closing ends the terminal and its tracked work. Jobs you started in the background can continue. After 8,192 tracked processes the folder can stay held until the Mac restarts.",
];
const ENVIRONMENT_NOTE: &str = "These values come from the AgentPane service, not from an open Terminal window. Claude starts without your shell startup files. A workspace terminal reads them as a login shell.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Capability {
    Claude,
    Shell,
}

pub(super) fn profiles() -> [Profile; 1] {
    [Profile {
        model: protection::MODEL.into(),
        effort: "medium".into(),
    }]
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Consent {
    review_key: String,
    allow_account_access: bool,
}

impl Consent {
    pub(super) fn valid(&self) -> bool {
        self.allow_account_access && self.review_key.len() == 64
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Prior {
    chat_id: String,
    epoch: String,
    version: i64,
}

// Immutable opening evidence. It lives in the command receipt of exactly one chat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    version: u32,
    pub mode: Capability,
    pub profile: Option<Profile>,
    session_id: Option<Uuid>,
    executable: PathBuf,
    executable_sha256: String,
    pub location: Location,
    pub predecessor: Option<String>,
}

impl Binding {
    pub(super) fn parse(raw: &str) -> Result<Self> {
        let binding: Self = serde_json::from_str(raw)?;
        let typed = match binding.mode {
            Capability::Claude => {
                binding
                    .profile
                    .as_ref()
                    .is_some_and(|selected| profiles().contains(selected))
                    && binding.session_id.is_some_and(|id| !id.is_nil())
            }
            Capability::Shell => {
                binding.profile.is_none()
                    && binding.session_id.is_none()
                    && binding.predecessor.is_none()
            }
        };
        ensure!(
            binding.version == 1 && typed && binding.location.consistent(),
            "Unknown native terminal record."
        );
        Ok(binding)
    }
}

const OPENINGS: &str = "opened.actor_key='desktop_chat' AND opened.operation_kind='chat_command'
    AND json_extract(opened.result_json,'$.state')='opening'
    AND json_extract(opened.result_json,'$.entity_kind')='chat'";

fn opening(db: &Connection, chat: &str) -> Result<Option<Binding>> {
    let mut query = db.prepare(&format!(
        "SELECT json_extract(opened.result_json,'$.detail.native') FROM operation_receipts opened
         WHERE {OPENINGS} AND json_extract(opened.result_json,'$.entity_id')=?1"
    ))?;
    let records = query
        .query_map([chat], |r| r.get::<_, Option<String>>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    match records.as_slice() {
        [] | [None] => Ok(None),
        [Some(raw)] => Binding::parse(raw).map(Some),
        _ => anyhow::bail!("Ambiguous native terminal record."),
    }
}

// Unreadable evidence counts as native, so recording controls stay unavailable.
pub(super) fn records_output(db: &Connection, chat: &str) -> bool {
    matches!(opening(db, chat), Ok(None))
}

// The receipts of deleted rows no longer claim a conversation.
fn conversation_claimed(db: &Connection, prior: &str, session: &str) -> Result<bool> {
    Ok(db.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM operation_receipts opened
               JOIN chats c ON c.id=json_extract(opened.result_json,'$.entity_id')
               WHERE {OPENINGS} AND (json_extract(opened.result_json,'$.detail.native.predecessor')=?1
                 OR (c.state!='closed'
                   AND json_extract(opened.result_json,'$.detail.native.session_id')=?2)))"
        ),
        params![prior, session],
        |r| r.get(0),
    )?)
}

fn closed_conversation(db: &Connection, prior: &Prior) -> Result<Binding> {
    const UNAVAILABLE: &str =
        "This conversation is open, changed or already continued. Refresh before continuing it.";
    let row: Option<(String, String, Option<String>, Option<String>)> = db
        .query_row(
            "SELECT folder,folder_key,repository_identity,project_id FROM chats
             WHERE id=?1 AND epoch=?2 AND version=?3 AND state='closed'",
            params![prior.chat_id, prior.epoch, prior.version],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let (folder, key, repository, project) = row.context(Refused(UNAVAILABLE))?;
    let binding = opening(db, &prior.chat_id)?.context(Refused(UNAVAILABLE))?;
    let session = binding.session_id.context(Refused(UNAVAILABLE))?;
    let location = &binding.location;
    ensure!(
        binding.mode == Capability::Claude
            && location.path == Path::new(&folder)
            && location.folder_key == key
            && location.repository.as_ref().map(|r| &r.identity) == repository.as_ref()
            && location.project.as_ref().map(|p| &p.id) == project.as_ref()
            && !conversation_claimed(db, &prior.chat_id, &session.to_string())?,
        Refused(UNAVAILABLE)
    );
    Ok(binding)
}

// Describes a saved row without exposing the provider conversation ID.
pub(super) fn describe(
    db: &Connection,
    chat: &str,
    folder: &str,
    closed: bool,
    raw: &str,
) -> Result<(Option<Profile>, Value)> {
    let Some(binding) = Binding::parse(raw)
        .ok()
        .filter(|binding| binding.location.path == Path::new(folder))
    else {
        return Ok((
            None,
            json!({"verified":false,"mode":null,"location":null,"continued_from":null,
            "can_continue":false,"continue_reason":"The saved terminal record cannot be verified."}),
        ));
    };
    let reason = match binding.session_id {
        None => "A workspace terminal cannot be continued. Open a new one.",
        Some(_) if !closed => "Close this terminal before continuing its conversation.",
        Some(session) if conversation_claimed(db, chat, &session.to_string())? => {
            "This conversation was already continued. Use its latest terminal."
        }
        Some(_) => "",
    };
    let location = &binding.location;
    let native = json!({"verified":true,"mode":binding.mode,
        "location":{"kind":location.kind,
            "linked":location.repository.as_ref()
                .is_some_and(|repo| !repo.common_directory.starts_with(&repo.root))},
        "continued_from":binding.predecessor,
        "can_continue":reason.is_empty(),"continue_reason":reason});
    Ok((binding.profile, native))
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct Variable {
    name: &'static str,
    value: String,
    origin: &'static str,
}

fn login_shell() -> Result<PathBuf> {
    let mut buffer = vec![0_u8; 16 * 1024];
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut found = std::ptr::null_mut();
    // The entry borrows buffer, which outlives the copied path below.
    let code = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            entry.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut found,
        )
    };
    ensure!(
        code == 0 && !found.is_null(),
        "Cannot find your login shell."
    );
    let entry = unsafe { entry.assume_init() };
    ensure!(!entry.pw_shell.is_null(), "Cannot find your login shell.");
    let shell = PathBuf::from(unsafe { CStr::from_ptr(entry.pw_shell) }.to_str()?);
    ensure!(shell.is_absolute(), "Cannot find your login shell.");
    Ok(shell)
}

// An explicit list keeps service role and control values out of the terminal.
fn environment(home: &Path) -> Result<Vec<Variable>> {
    let variable = |name, value: String, origin| Variable {
        name,
        value,
        origin,
    };
    let mut values = vec![
        variable(
            "HOME",
            home.to_str().context("Invalid home folder.")?.to_owned(),
            "AgentPane service",
        ),
        variable(
            "SHELL",
            login_shell()?
                .to_str()
                .context("Invalid shell.")?
                .to_owned(),
            "Mac account",
        ),
        variable("TERM", "xterm-256color".into(), "AgentPane terminal"),
    ];
    for name in ["PATH", "USER", "LOGNAME", "TMPDIR"] {
        if let Some(value) = std::env::var_os(name) {
            let value = value
                .into_string()
                .map_err(|_| anyhow::anyhow!("The service environment is not valid text."))?;
            values.push(variable(name, value, "AgentPane service"));
        }
    }
    values.push(match std::env::var("LANG") {
        Ok(value) => variable("LANG", value, "AgentPane service"),
        Err(_) => variable("LANG", "en_US.UTF-8".into(), "AgentPane default"),
    });
    Ok(values)
}

fn executable(store: &Store, capability: Capability) -> Result<ExecutableFingerprint> {
    match capability {
        Capability::Claude => {
            let image = protection::eligible(store)?;
            ensure!(
                image.sha256.as_deref() == Some(CLAUDE_DIGEST),
                "Native Claude needs the verified Claude Code 2.1.358 build."
            );
            Ok(image)
        }
        Capability::Shell => {
            ensure!(
                cfg!(all(target_os = "macos", target_arch = "aarch64"))
                    && Path::new("/usr/bin/sandbox-exec").is_file(),
                "A workspace terminal needs the verified Apple silicon macOS sandbox."
            );
            let shell = login_shell()?;
            ensure!(
                SHELLS.iter().any(|known| shell == Path::new(known)),
                "A workspace terminal supports the macOS zsh and bash login shells."
            );
            let image = providers::executable_fingerprint(&shell)
                .context("Cannot verify your login shell.")?;
            ensure!(
                image.canonical_path == shell
                    && image.sha256.is_some()
                    && fs::metadata(&shell)?.uid() == 0,
                "Your login shell is not the macOS system shell."
            );
            Ok(image)
        }
    }
}

fn review_key(
    capability: Capability,
    image: &ExecutableFingerprint,
    environment: &[Variable],
) -> Result<String> {
    json_hash(&(
        "native-review-v2",
        capability,
        image,
        environment,
        DISCLOSURES,
        ENVIRONMENT_NOTE,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewRequest {
    version: u32,
}

pub(super) fn review(app: &Application, body: Value) -> Result<Value> {
    let request: ReviewRequest =
        serde_json::from_value(body).context("Invalid native terminal review.")?;
    ensure!(request.version == 1, "Invalid native terminal review.");
    let environment = environment(&protection::checked_home(app)?)?;
    let capability = |capability| {
        let checked = super::service_ready(app)
            .and_then(|()| executable(&app.store, capability))
            .and_then(|image| Ok((review_key(capability, &image, &environment)?, image)));
        match checked {
            Ok((key, image)) => json!({"available":true,"reason":"","review_key":key,
                "executable":image.canonical_path}),
            Err(error) => json!({"available":false,"reason":error.to_string(),
                "review_key":null,"executable":null}),
        }
    };
    let mut claude = capability(Capability::Claude);
    claude["profiles"] = json!(profiles());
    Ok(
        json!({"version":1,"claude":claude,"shell":capability(Capability::Shell),
        "environment":environment,"environment_note":ENVIRONMENT_NOTE,
        "disclosures":DISCLOSURES}),
    )
}

pub(super) struct Native {
    pub binding: Binding,
    pub environment: Vec<Variable>,
    pub prior: Option<Prior>,
}

impl Native {
    pub(super) fn environment(&self) -> impl Iterator<Item = (&str, &str)> {
        self.environment
            .iter()
            .map(|variable| (variable.name, variable.value.as_str()))
    }

    pub(super) fn arguments(&self) -> Result<Vec<String>> {
        let binding = &self.binding;
        if binding.mode == Capability::Shell {
            return Ok(vec!["-l".into()]);
        }
        let profile = binding.profile.as_ref().context("Missing model.")?;
        let session = binding
            .session_id
            .context("Missing conversation.")?
            .to_string();
        let model = [
            "--model".into(),
            profile.model.clone(),
            "--effort".into(),
            profile.effort.clone(),
        ];
        Ok(if binding.predecessor.is_some() {
            model
                .into_iter()
                .chain(["--resume".into(), session])
                .collect()
        } else {
            ["--session-id".into(), session]
                .into_iter()
                .chain(model)
                .collect()
        })
    }

    pub(super) fn require_available(&self, db: &Connection) -> Result<()> {
        let Some(prior) = &self.prior else {
            return Ok(());
        };
        let current = closed_conversation(db, prior)?;
        ensure!(
            current.session_id == self.binding.session_id
                && current.profile == self.binding.profile
                && current.location.folder_key == self.binding.location.folder_key,
            Refused("The conversation changed. Refresh before continuing it.")
        );
        Ok(())
    }

    // A provider update can replace the installed command while this terminal runs.
    // Resolve it again only before launch, then track the admitted file.
    pub(super) fn admit(&self, app: &Application, plan: &Launch) -> Result<()> {
        ensure!(
            executable(&app.store, self.binding.mode)? == plan.image,
            CHANGED_REVIEW
        );
        Ok(())
    }

    pub(super) fn check_input(&self, app: &Application, plan: &Launch) -> Result<()> {
        let image = &plan.image;
        let file = fs::metadata(&image.canonical_path)?;
        ensure!(
            app.dispatch_enabled()
                && !app.is_draining()
                && protection::folder_key(&plan.folder)? == plan.key
                && file.dev() == image.device
                && file.ino() == image.inode
                && file.len() == image.bytes
                && file.mtime() == image.modified_seconds
                && file.mtime_nsec() == image.modified_nanos,
            "The folder, program or service changed. Close this terminal."
        );
        Ok(())
    }

    pub(super) fn revalidate(&self, app: &Application, plan: &Launch) -> Result<()> {
        self.check_input(app, plan)?;
        self.binding.location.verify()?;
        if self.binding.mode == Capability::Claude {
            let digest = plan
                .image
                .sha256
                .as_deref()
                .context("Missing Claude identity.")?;
            let version =
                protection::verified_version(digest).context("Unknown Claude version.")?;
            app.store
                .compatibility_bundles
                .catalog()
                .context("Native Claude needs the current signed withdrawal list.")?
                .require_first_use_mapping(
                    Provider::Claude,
                    version,
                    version,
                    "chat",
                    digest,
                    &plan.image.helper_sha256,
                )?;
        }
        ensure!(
            policy(app, &plan.home, &plan.folder)? == plan.policy,
            "The terminal protections changed. Close this terminal."
        );
        Ok(())
    }
}

pub(super) fn prepare(app: &Application, cmd: &Command, id: &str) -> Result<Launch> {
    let home = protection::checked_home(app)?;
    let (mode, consent) = match cmd {
        Command::OpenNativeClaude { consent, .. }
        | Command::ContinueNativeClaude { consent, .. } => (Capability::Claude, consent),
        Command::OpenNativeShell { consent, .. } => (Capability::Shell, consent),
        _ => anyhow::bail!("Expected a native terminal"),
    };
    let image = executable(&app.store, mode)?;
    let environment = environment(&home)?;
    ensure!(
        consent.review_key == review_key(mode, &image, &environment)?,
        Refused(CHANGED_REVIEW)
    );
    let (location, profile, session_id, prior) = match cmd {
        Command::OpenNativeClaude {
            location, profile, ..
        } => (
            Location::select(app, &home, location, id)?,
            Some(profile.clone()),
            Some(Uuid::new_v4()),
            None,
        ),
        Command::ContinueNativeClaude { prior, profile, .. } => {
            let db = app.store.lock()?;
            let previous = closed_conversation(&db, prior)?;
            ensure!(
                previous.profile.as_ref() == Some(profile),
                Refused("Continue this conversation with its original model and effort.")
            );
            (
                previous.location.reopen(&db)?,
                previous.profile,
                previous.session_id,
                Some(prior.clone()),
            )
        }
        Command::OpenNativeShell { location, .. } => (
            Location::select(app, &home, location, id)?,
            None,
            None,
            None,
        ),
        _ => anyhow::bail!("Expected a native terminal"),
    };
    protection::outside_app_storage(&location.path)?;
    ensure!(
        !location.path.components().any(|part| matches!(
            part.as_os_str().to_str(),
            Some(".git" | ".trip" | ".agentpane" | "AgentPane.app")
        )),
        Refused("Choose a starting folder outside Git and task controls.")
    );
    let policy = policy(app, &home, &location.path)?;
    location.verify().context(Refused(MOVED))?;
    Ok(Launch {
        mode: SessionMode::Terminal,
        profile: profile.clone().unwrap_or_default(),
        project: None,
        session_id: session_id.unwrap_or_default(),
        home,
        folder: location.path.clone(),
        key: location.folder_key.clone(),
        repository: location
            .repository
            .as_ref()
            .map(|repo| repo.identity.clone()),
        policy,
        boot: crate::supervisor::system_boot_identity()?,
        native: Some(Native {
            binding: Binding {
                version: 1,
                mode,
                profile,
                session_id,
                executable: image.canonical_path.clone(),
                executable_sha256: image.sha256.clone().context("Missing program identity.")?,
                location,
                predecessor: prior.as_ref().map(|prior| prior.chat_id.clone()),
            },
            environment,
            prior,
        }),
        image,
    })
}

// Protects only AgentPane. Provider and macOS policy still govern personal files.
pub(super) fn policy(app: &Application, home: &Path, folder: &Path) -> Result<String> {
    let mut guarded = vec![
        app.paths.root.clone(),
        app.paths.socket_dir.clone(),
        crate::database::default_backup_root(&app.paths)?,
        std::env::current_exe()?.canonicalize()?,
        PathBuf::from("/Applications/AgentPane.app"),
    ];
    for path in [&app.paths.database, &app.paths.artifacts] {
        if !path.starts_with(&app.paths.root) {
            guarded.push(path.clone());
        }
    }
    let (owner, _, _) = crate::service::owner_identity()?;
    for base in [owner.as_path(), home] {
        ensure!(
            !protection::overlap(folder, &base.join("Library/Keychains"))
                && [".ssh", ".aws", ".codex", ".claude"]
                    .iter()
                    .all(|name| !folder.starts_with(base.join(name))),
            Refused("Choose a starting folder outside sign-in and credential folders.")
        );
        for name in [
            "Library/Application Support/AgentPane",
            "Library/Caches/AgentPane",
            "Library/Logs/AgentPane",
            "Library/LaunchAgents",
            "Applications/AgentPane.app",
        ] {
            guarded.push(base.join(name));
        }
    }
    let mut roots = std::collections::BTreeSet::new();
    crate::service::ownership::backup_directories(
        &owner,
        &app.paths,
        &mut roots,
        std::time::Instant::now() + std::time::Duration::from_secs(2),
    )?;
    guarded.extend(roots);
    let mut profile = String::from(
        r##"(version 1)
(allow default)
(deny network-outbound (remote unix-socket (regex #"/(control|role)[.]sock$")))
(deny file-read* file-write* (regex #"^/(private/)?tmp/agentpane-[0-9a-f]+/")
    (regex #"/(AgentPane[.]app|[.]agentpane|Application Support/AgentPane|hooks/v1)(/|$)")
    (regex #"/(state/agentpane[.]sqlite3|run/instance[.](json|lock)|agentpane[.]jsonl|database[.]sqlite3)"))
"##,
    );
    protection::deny_roots(&mut profile, folder, guarded)?;
    protection::check_policy_size(&profile)?;
    Ok(profile)
}
