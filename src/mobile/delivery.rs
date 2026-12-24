use super::access::Feature;
use super::companion::Call;
use super::receipts::{Job, Outcome};
use super::summary;
use super::transport::Failure;
use crate::{operations::Application, store::json_hash};
use anyhow::{ensure, Context, Result};
use publication::{Content, Local, Source};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::{fs::MetadataExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[path = "delivery_admin.rs"]
mod admin;
#[cfg(test)]
#[path = "delivery_tests.rs"]
mod delivery_tests;
#[path = "publication.rs"]
mod publication;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Step {
    Branch,
    Commit,
    Pull,
    Merge,
}

impl Step {
    fn permission(self) -> Feature {
        match self {
            Self::Branch | Self::Commit | Self::Pull => Feature::Publish,
            Self::Merge => Feature::Merge,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Request {
    Preview {},
    Confirm {
        step: Step,
        source: String,
        proof: String,
    },
}

fn digest(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn oid(s: &str) -> bool {
    digest(s, 40)
}

fn nonblocking(pipe: &impl AsRawFd) -> Result<()> {
    use nix::fcntl::{fcntl, FcntlArg, OFlag};
    fcntl(pipe.as_raw_fd(), FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Release {
    Unstarted,
    Recorded,
    Exposed,
}

impl Release {
    fn failure(self) -> Outcome {
        match self {
            Self::Unstarted | Self::Recorded => Outcome::Refused,
            Self::Exposed => Outcome::Uncertain,
        }
    }
}

struct Mutation<'a> {
    job: &'a Job,
    plan: &'a Plan,
    release: &'a mut Release,
}

// One nonblocking write per admission. A partial request can disclose files
// even if GitHub never receives valid JSON.
fn write_input<W: Write>(
    writer: &mut Option<W>,
    remaining: &mut &[u8],
    mutation: Option<&mut Mutation<'_>>,
) -> Result<()> {
    let bytes = *remaining;
    let size = bytes.len();
    let mut write = |limit: usize| -> Result<bool> {
        if bytes.is_empty() {
            writer.take();
            return Ok(false);
        }
        let pipe = writer.as_mut().context(Failure::Blocked)?;
        match pipe.write(&bytes[..limit]) {
            Ok(0) => Err(Failure::Blocked.into()),
            Ok(n) => {
                *remaining = &bytes[n..];
                if remaining.is_empty() {
                    writer.take();
                }
                Ok(true)
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(false),
            Err(e) => Err(e.into()),
        }
    };
    let Some(mutation) = mutation else {
        return write(size).map(drop);
    };
    let job = mutation.job;
    let plan = mutation.plan;
    let key = &job.intent.key;
    job.handoff(|db| {
        current(
            db,
            &key.project,
            key.target.task().context(Failure::Invalid)?,
            &plan.source,
        )?;
        if *mutation.release == Release::Unstarted {
            admin::record_launch(db, job, plan)?;
            *mutation.release = Release::Recorded;
        } else {
            admin::check_launch(db, job, plan)?;
        }
        ensure!(
            !job.app.is_draining() && Instant::now() < job.deadline,
            Failure::Blocked
        );
        // Keep the closing brace for a final validated write and close.
        if write(size.saturating_sub(1).clamp(1, 8192))? {
            *mutation.release = Release::Exposed;
        }
        Ok(())
    })
}

fn bounded(
    mut cmd: Command,
    input: &[u8],
    limit: usize,
    deadline: Instant,
    check: &dyn Fn() -> Result<()>,
    mut mutation: Option<Mutation<'_>>,
) -> Result<Vec<u8>> {
    ensure!(
        input.len() <= 4 * 1024 * 1024 && Instant::now() < deadline,
        Failure::Blocked
    );
    check()?;
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = cmd.spawn()?;
    let mut writer = child.stdin.take();
    let result = (|| -> Result<Vec<u8>> {
        let mut reader = child.stdout.take().context(Failure::Blocked)?;
        nonblocking(writer.as_ref().context(Failure::Blocked)?)?;
        nonblocking(&reader)?;
        let mut remaining = input;
        let mut output = Vec::new();
        let mut buffer = [0; 8192];
        loop {
            check()?;
            ensure!(Instant::now() < deadline, Failure::Blocked);
            if writer.is_some() {
                write_input(&mut writer, &mut remaining, mutation.as_mut())?;
            }
            match reader.read(&mut buffer) {
                Ok(0) => {
                    if let Some(status) = child.try_wait()? {
                        ensure!(
                            status.success() && remaining.is_empty() && writer.is_none(),
                            Failure::Blocked
                        );
                        return Ok(output);
                    }
                }
                Ok(n) => {
                    ensure!(output.len() + n <= limit, Failure::Blocked);
                    output.extend_from_slice(&buffer[..n]);
                    continue;
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.into()),
            }
            std::thread::sleep(Duration::from_millis(3));
        }
    })();
    if result.is_err() {
        // Keep incomplete stdin open until the child has been stopped.
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn executable() -> Result<PathBuf> {
    for prefix in ["/opt/homebrew", "/usr/local"] {
        let path = Path::new(prefix).join("bin/gh");
        if !path.try_exists()? {
            continue;
        }
        let real = path.canonicalize()?;
        let cellar = Path::new(prefix).join("Cellar/gh");
        ensure!(
            real == path || (real.starts_with(&cellar) && real.ends_with("bin/gh")),
            Failure::Blocked
        );
        let meta = real.metadata()?;
        // SAFETY: geteuid has no pointer arguments or preconditions.
        let uid = unsafe { libc::geteuid() };
        ensure!(
            meta.is_file()
                && meta.mode() & 0o6022 == 0
                && meta.mode() & 0o111 != 0
                && (meta.uid() == 0 || meta.uid() == uid),
            Failure::Blocked
        );
        for parent in real.ancestors().skip(1) {
            let dir = parent.metadata()?;
            ensure!(
                dir.is_dir() && dir.mode() & 0o002 == 0 && (dir.uid() == 0 || dir.uid() == uid),
                Failure::Blocked
            );
        }
        return Ok(real);
    }
    Err(Failure::Blocked.into())
}

fn github(
    query: &str,
    variables: Value,
    deadline: Instant,
    check: &dyn Fn() -> Result<()>,
    mutation: Option<Mutation<'_>>,
) -> Result<Value> {
    ensure!(
        match &mutation {
            Some(_) => query.starts_with("mutation("),
            None => query == INSPECT,
        },
        Failure::Invalid
    );
    let input = serde_json::to_vec(&json!({"query":query,"variables":variables}))?;
    let home = std::env::var_os("HOME").context(Failure::Blocked)?;
    let mut cmd = Command::new(executable()?);
    // Only the fixed GraphQL endpoint. Never follow a repository URL, use
    // user extensions, interpolate a query, or inherit tokens/proxies/debug.
    cmd.current_dir("/")
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("GH_HOST", "github.com")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1")
        .env("GH_PAGER", "cat")
        .env("NO_COLOR", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "api",
            "graphql",
            "--hostname",
            "github.com",
            "--method",
            "POST",
            "--input",
            "-",
        ]);
    let bytes = bounded(cmd, &input, 196608, deadline, check, mutation)?;
    let mut frame: Value = serde_json::from_slice(&bytes)?;
    ensure!(
        frame.get("errors").is_none() && frame["data"].is_object(),
        Failure::Blocked
    );
    Ok(frame["data"].take())
}

const INSPECT: &str = r#"query($owner:String!,$name:String!,$branch:String!,$qualified:String!) {
 viewer { id login }
 repository(owner:$owner,name:$name) {
  id nameWithOwner isArchived isDisabled isFork viewerPermission mergeCommitAllowed
  defaultBranchRef { name target { oid } }
  ref(qualifiedName:$qualified) { id name target { oid ... on Commit {
   message tree { oid } parents(first:2) { totalCount nodes { oid } }
  } } }
  pullRequests(headRefName:$branch,first:2) { totalCount nodes {
   id number title url state merged isDraft isCrossRepository headRefName baseRefName
   headRefOid baseRefOid headRepository { id } baseRepository { id }
   mergeable mergeStateStatus reviewDecision autoMergeRequest { enabledAt }
   commits(first:2) { totalCount nodes { commit { oid message tree { oid } parents(first:2) { totalCount nodes { oid } } statusCheckRollup {
    state contexts(first:50) { totalCount nodes {
     ... on CheckRun { id status conclusion }
     ... on StatusContext { id state }
    } }
   } } } }
   mergeCommit { oid parents(first:2) { totalCount nodes { oid } } }
  } }
 }
}"#;

fn inspect(
    repo: &str,
    branch: &str,
    deadline: Instant,
    check: &dyn Fn() -> Result<()>,
) -> Result<Value> {
    let (owner, name) = repo.split_once('/').context(Failure::Blocked)?;
    let data = github(
        INSPECT,
        json!({"owner":owner,"name":name,"branch":branch,"qualified":format!("refs/heads/{branch}")}),
        deadline,
        check,
        None,
    )?;
    let r = &data["repository"];
    ensure!(
        r["nameWithOwner"] == repo
            && r["id"].as_str().is_some_and(summary::id)
            && data["viewer"]["id"].as_str().is_some_and(summary::id),
        Failure::Blocked
    );
    Ok(data)
}

fn branch_name(task: &str, saved: &Source) -> Result<String> {
    Ok(format!(
        "agentpane/{}-{}",
        &json_hash(&task)?[..12],
        saved.snapshot
    ))
}

fn headline(branch: &str) -> String {
    format!(
        "Apply accepted result {}",
        branch.trim_start_matches("agentpane/")
    )
}

fn green(rollup: &Value) -> bool {
    let contexts = &rollup["contexts"];
    rollup["state"] == "SUCCESS"
        && contexts["nodes"].as_array().is_some_and(|nodes| {
            !nodes.is_empty()
                && nodes.len() <= 50
                && contexts["totalCount"] == nodes.len()
                && nodes.iter().all(|c| {
                    c["id"].is_string()
                        && (c["state"] == "SUCCESS"
                            || (c["status"] == "COMPLETED" && c["conclusion"] == "SUCCESS"))
                })
        })
}

fn mergeable(r: &Value, pr: &Value) -> bool {
    r["mergeCommitAllowed"] == true
        && r["viewerPermission"] == "WRITE"
        && pr["state"] == "OPEN"
        && pr["merged"] == false
        && pr["isDraft"] == false
        && pr.get("autoMergeRequest") == Some(&Value::Null)
        && pr["reviewDecision"] == "APPROVED"
        && pr["mergeable"] == "MERGEABLE"
        && pr["mergeStateStatus"] == "CLEAN"
        && green(&pr["commits"]["nodes"][0]["commit"]["statusCheckRollup"])
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct Plan {
    step: Step,
    repo: String,
    repository: String,
    branch: String,
    target: String,
    base: String,
    tree: String,
    head: String,
    pull: String,
    number: u64,
    account: String,
    source: String,
    proof: String,
}

impl Plan {
    fn commit_matches(&self, r: &Value) -> bool {
        r["ref"]["name"] == self.branch && self.exact_commit(&r["ref"]["target"])
    }

    fn exact_commit(&self, commit: &Value) -> bool {
        commit["oid"].as_str().is_some_and(oid)
            && commit["parents"]["totalCount"] == 1
            && commit["parents"]["nodes"][0]["oid"] == self.base
            && commit["tree"]["oid"] == self.tree
            && commit["message"] == headline(&self.branch)
    }

    fn pull_matches(&self, pr: &Value) -> bool {
        let number = pr["number"].as_u64().unwrap_or_default();
        number > 0
            && pr["id"].as_str().is_some_and(summary::id)
            && pr["url"] == format!("https://github.com/{}/pull/{number}", self.repo)
            && pr["title"] == headline(&self.branch)
            && pr["isCrossRepository"] == false
            && pr["headRepository"]["id"] == self.repository
            && pr["baseRepository"]["id"] == self.repository
            && pr["headRefName"] == self.branch
            && pr["baseRefName"] == self.target
            && pr["headRefOid"] == self.head
            && pr["commits"]["totalCount"] == 1
            && pr["commits"]["nodes"][0]["commit"]["oid"] == self.head
            && self.exact_commit(&pr["commits"]["nodes"][0]["commit"])
    }

    fn applied(&self, r: &Value) -> bool {
        if r["id"] != self.repository || r["nameWithOwner"] != self.repo {
            return false;
        }
        let pr = &r["pullRequests"]["nodes"][0];
        match self.step {
            Step::Branch => {
                r["ref"]["name"] == self.branch && r["ref"]["target"]["oid"] == self.base
            }
            Step::Commit => self.commit_matches(r),
            Step::Pull => {
                r["pullRequests"]["totalCount"] == 1
                    && self.pull_matches(pr)
                    && pr["baseRefOid"] == self.base
            }
            Step::Merge => {
                let merge = &pr["mergeCommit"];
                r["pullRequests"]["totalCount"] == 1
                    && pr["id"] == self.pull
                    && pr["number"] == self.number
                    && self.pull_matches(pr)
                    && pr["merged"] == true
                    && pr["state"] == "MERGED"
                    && merge["oid"].as_str().is_some_and(oid)
                    && merge["parents"]["totalCount"] == 2
                    && merge["parents"]["nodes"][0]["oid"] == self.base
                    && merge["parents"]["nodes"][1]["oid"] == self.head
            }
        }
    }

    fn mutation(&self, r: &Value, content: &Content) -> (&'static str, Value) {
        let title = headline(&self.branch);
        match self.step {
            Step::Branch=>("mutation($input:CreateRefInput!){createRef(input:$input){ref{id}}}",
                json!({"repositoryId":self.repository,"name":format!("refs/heads/{}",self.branch),"oid":self.base})),
            Step::Commit=>("mutation($input:CreateCommitOnBranchInput!){createCommitOnBranch(input:$input){commit{oid}}}",
                json!({"branch":{"id":r["ref"]["id"]},"expectedHeadOid":self.base,"message":{"headline":title},
                    "fileChanges":{"additions":content.additions,"deletions":content.deletions}})),
            Step::Pull=>("mutation($input:CreatePullRequestInput!){createPullRequest(input:$input){pullRequest{id}}}",
                json!({"repositoryId":self.repository,"baseRefName":self.target,"headRefName":self.branch,
                       "title":title,"maintainerCanModify":false})),
            Step::Merge=>("mutation($input:MergePullRequestInput!){mergePullRequest(input:$input){pullRequest{id}}}",
                json!({"pullRequestId":self.pull,"expectedHeadOid":self.head,"mergeMethod":"MERGE"})),
        }
    }
}

struct Review {
    plan: Plan,
    remote: Value,
    content: Content,
    ready: bool,
}

fn field(value: &Value) -> Result<String> {
    Ok(value
        .as_str()
        .filter(|s| summary::id(s))
        .context(Failure::Blocked)?
        .to_owned())
}

fn review(
    local: &Local<'_>,
    app: &Application,
    task: &str,
    project: &str,
    grant: &str,
) -> Result<Review> {
    let saved = local.saved;
    let repo = local.origin()?;
    let branch = branch_name(task, saved)?;
    let content = local.content(app, task, project)?;
    let remote = inspect(&repo, &branch, local.deadline, local.check)?;
    let r = &remote["repository"];
    let target = field(&r["defaultBranchRef"]["name"])?;
    ensure!(
        target
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            && !summary::private(&target)
            && r["isArchived"] == false
            && r["isDisabled"] == false
            && r["isFork"] == false
            && matches!(
                r["viewerPermission"].as_str(),
                Some("WRITE" | "MAINTAIN" | "ADMIN")
            ),
        Failure::Blocked
    );
    let account = field(&remote["viewer"]["login"])?;
    ensure!(
        account
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !summary::private(&account),
        Failure::Blocked
    );
    let mut plan = Plan {
        step: Step::Branch,
        repo,
        repository: field(&r["id"])?,
        branch,
        target,
        base: saved.base.clone(),
        tree: content.tree.clone(),
        head: String::new(),
        pull: String::new(),
        number: 0,
        account,
        source: json_hash(saved)?,
        proof: String::new(),
    };
    let prs = &r["pullRequests"];
    let count = prs["totalCount"].as_u64().context(Failure::Blocked)?;
    ensure!(
        count <= 1
            && prs["nodes"]
                .as_array()
                .is_some_and(|nodes| nodes.len() == count as usize),
        Failure::Blocked
    );
    let pr = &prs["nodes"][0];
    let mut ready = r["defaultBranchRef"]["target"]["oid"] == saved.base;
    if count == 1 {
        plan.step = Step::Merge;
        plan.head = field(&pr["headRefOid"])?;
        plan.number = pr["number"].as_u64().context(Failure::Blocked)?;
        plan.pull = field(&pr["id"])?;
        ensure!(oid(&plan.head) && plan.pull_matches(pr), Failure::Replaced);
        ready &= pr["baseRefOid"] == saved.base
            && plan.commit_matches(r)
            && r["ref"]["target"]["oid"] == plan.head
            && mergeable(r, pr);
    } else if r.get("ref") != Some(&Value::Null) {
        ensure!(
            r["ref"]["name"] == plan.branch && r["ref"]["id"].is_string(),
            Failure::Replaced
        );
        plan.head = field(&r["ref"]["target"]["oid"])?;
        if plan.head == saved.base {
            plan.step = Step::Commit;
        } else {
            ensure!(plan.commit_matches(r), Failure::Replaced);
            plan.step = Step::Pull;
        }
    }
    plan.proof = json_hash(&(
        &plan,
        &remote,
        grant,
        app.paths.root_key(),
        app.service_boot_id(),
        project,
        task,
    ))?;
    Ok(Review {
        plan,
        remote,
        content,
        ready,
    })
}

fn projection(saved: &Source, view: &Review, feature: Feature, available: bool) -> Result<Value> {
    let plan = &view.plan;
    let r = &view.remote["repository"];
    let pr = &r["pullRequests"]["nodes"][0];
    let rollup = &pr["commits"]["nodes"][0]["commit"]["statusCheckRollup"];
    let reviews: Vec<_> = saved
        .reviews
        .iter()
        .map(|item| {
            let kind = match item["kind"].as_str() {
                Some("plan") => "Plan",
                Some("code") => "Code",
                Some("final") => "Final",
                _ => "Other",
            };
            let outcome = match item["verdict"].as_str() {
                Some("approved") => "Approved",
                Some("request_changes" | "changes_requested") => "Changes requested",
                Some("needs_rework") => "Needs rework",
                Some("rejected") => "Rejected",
                _ => "No confirmed verdict",
            };
            format!("{kind} · {outcome}")
        })
        .collect();
    let mut value = json!({"repo":plan.repo,"account":plan.account,"branch":plan.branch,"target":plan.target,
        "base":plan.base,"currentBase":field(&r["defaultBranchRef"]["target"]["oid"])?,
        "tree":plan.tree,"snapshot":saved.snapshot,"hash":saved.hash,"head":plan.head,
        "title":headline(&plan.branch),"reviews":reviews,"checks":saved.checks.iter().map(|(_,name)|name).collect::<Vec<_>>(),
        "changes":view.content.changes,"step":plan.step,"source":plan.source,"proof":plan.proof,
        "available":available,"ready":view.ready && available && plan.step.permission()==feature});
    if plan.step == Step::Merge {
        ensure!(
            matches!(pr["state"].as_str(), Some("OPEN" | "CLOSED" | "MERGED")),
            Failure::Blocked
        );
        value["pull"] = json!({"url":pr["url"],"state":pr["state"],"green":green(rollup),
            "approved":pr["reviewDecision"]=="APPROVED","clean":pr["mergeStateStatus"]=="CLEAN",
            "conflicts":match pr["mergeable"].as_str(){Some("CONFLICTING")=>"YES",Some("MERGEABLE")=>"NO",_=>"UNKNOWN"}});
    }
    Ok(value)
}

pub(super) fn handle(call: &Call<'_>, request: Request) -> Result<Value> {
    ensure!(
        matches!(call.feature, Feature::Publish | Feature::Merge)
            && call.scope.allows(call.project, Feature::Review),
        Failure::Unauthorized
    );
    match &request {
        Request::Preview {} => ensure!(call.intent.is_none(), Failure::Invalid),
        Request::Confirm { step, .. } => ensure!(
            call.intent.is_some() && step.permission() == call.feature,
            Failure::Invalid
        ),
    }
    let task = call.target.task().context(Failure::Invalid)?;
    let saved = {
        let db = call.app.store.lock()?;
        let _grant = call.scope.authorize()?;
        super::companion::check_target(&db, call.scope, call.project, call.target, call.feature)?;
        publication::source(&db, call.project, task)?
    };
    let check = || {
        drop(call.scope.authorize()?);
        ensure!(!call.app.is_draining(), Failure::Blocked);
        (call.check_peer)()
    };
    let local = Local {
        saved: &saved,
        deadline: Instant::now() + Duration::from_secs(8),
        check: &check,
    };
    match request {
        Request::Preview {} => {
            let view = review(&local, call.app, task, call.project, &call.scope.grant)?;
            call.read(|db, _, _| {
                current(db, call.project, task, &view.plan.source)?;
                projection(
                    &saved,
                    &view,
                    call.feature,
                    admin::available(db, &view.plan)?,
                )
            })
        }
        Request::Confirm {
            step,
            source,
            proof,
        } => {
            ensure!(
                digest(&proof, 64) && source == json_hash(&saved)?,
                Failure::Replaced
            );
            let repo = local.origin()?;
            let branch = branch_name(task, &saved)?;
            let reservation = json!({"repo":repo,"branch":branch,"step":step,"source":source,
                "proof":proof,"guardedInput":true,"boot":call.app.service_boot_id()});
            call.enqueue(
                |tx| {
                    current(tx, call.project, task, &source)?;
                    admin::reserve(tx, &reservation)?;
                    Ok(reservation.clone())
                },
                move |job| run(job, &saved, step, &proof, &repo),
            )
        }
    }
}

fn current(db: &Connection, project: &str, task: &str, expected: &str) -> Result<()> {
    ensure!(
        json_hash(&publication::source(db, project, task)?)? == expected,
        Failure::Replaced
    );
    Ok(())
}

fn run(job: &Job, saved: &Source, step: Step, proof: &str, repo: &str) -> Result<Outcome> {
    let key = &job.intent.key;
    let task = key.target.task().context(Failure::Invalid)?;
    let check = || job.check();
    let local = Local {
        saved,
        deadline: job.deadline,
        check: &check,
    };
    let mut release = Release::Unstarted;
    let mut perform = || -> Result<Outcome> {
        job.handoff(|db| current(db, &key.project, task, &json_hash(saved)?))?;
        ensure!(local.origin()? == repo, Failure::Replaced);
        let view = review(&local, &job.app, task, &key.project, &job.scope.grant)?;
        let plan = &view.plan;
        ensure!(
            view.ready && plan.step == step && plan.proof == proof && local.origin()? == plan.repo,
            Failure::Replaced
        );
        let (query, input) = plan.mutation(&view.remote["repository"], &view.content);
        let reply = github(
            query,
            json!({"input":input}),
            job.deadline,
            &check,
            Some(Mutation {
                job,
                plan,
                release: &mut release,
            }),
        );
        // Even an error after handoff may have changed the repository.
        if release != Release::Exposed {
            reply?;
            return Err(Failure::Blocked.into());
        }
        job.check()?;
        let data = inspect(&plan.repo, &plan.branch, job.deadline, &check)?;
        admin::settle(&job.app, &job.intent.id, plan, &data["repository"])?;
        Ok(Outcome::Applied)
    };
    match perform() {
        Ok(outcome) => Ok(outcome),
        Err(_) => Ok(release.failure()),
    }
}

pub(super) fn readback(app: &Application, operation: Option<&str>) -> Result<Value> {
    admin::readback(app, operation)
}
