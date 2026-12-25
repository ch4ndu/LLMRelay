use super::{digest, oid, service::Outcome, Application, Failure, Feature};
use crate::mobile::summary;
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::{fs::MetadataExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Step {
    Branch,
    Commit,
    Pull,
    Merge,
}

fn nonblocking(pipe: &impl AsRawFd) -> Result<()> {
    use nix::fcntl::{fcntl, FcntlArg, OFlag};
    fcntl(pipe.as_raw_fd(), FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
    Ok(())
}

fn bounded(
    mut cmd: Command,
    input: &[u8],
    limit: usize,
    deadline: Instant,
    check: &dyn Fn() -> Result<()>,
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
            if let Some(pipe) = writer.as_mut() {
                match pipe.write(remaining) {
                    Ok(0) => return Err(Failure::Blocked.into()),
                    Ok(n) => remaining = &remaining[n..],
                    Err(e) if e.kind() == ErrorKind::WouldBlock => (),
                    Err(e) => return Err(e.into()),
                }
                if remaining.is_empty() {
                    writer.take();
                }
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

fn github(variables: Value, deadline: Instant, check: &dyn Fn() -> Result<()>) -> Result<Value> {
    let input = serde_json::to_vec(&json!({"query":INSPECT,"variables":variables}))?;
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
    let bytes = bounded(cmd, &input, 196608, deadline, check)?;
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
  id nameWithOwner
  ref(qualifiedName:$qualified) { id name target { oid ... on Commit {
   message tree { oid } parents(first:2) { totalCount nodes { oid } }
  } } }
  pullRequests(headRefName:$branch,first:2) { totalCount nodes {
   id number title url state merged isDraft isCrossRepository headRefName baseRefName
   headRefOid baseRefOid headRepository { id } baseRepository { id }
   commits(first:2) { totalCount nodes { commit { oid message tree { oid } parents(first:2) { totalCount nodes { oid } } } } }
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
        json!({"owner":owner,"name":name,"branch":branch,"qualified":format!("refs/heads/{branch}")}),
        deadline,
        check,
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

fn headline(branch: &str) -> String {
    format!(
        "Apply accepted result {}",
        branch.trim_start_matches("agentpane/")
    )
}

#[derive(Deserialize)]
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
}

pub(super) fn recover(
    app: &Application,
    marker: &Value,
    feature: Feature,
    previous_boot: bool,
) -> Result<Outcome> {
    let Some(raw) = marker.get("plan") else {
        // Earlier clients could expose a prefix before saving the plan.
        ensure!(
            marker["guardedInput"] == true && previous_boot,
            Failure::Busy
        );
        return Ok(Outcome::Refused);
    };
    let plan: Plan = serde_json::from_value(raw.clone())?;
    ensure!(
        crate::delivery::valid_repository(&plan.repo)
            && !summary::private(&plan.repo)
            && plan
                .branch
                .strip_prefix("agentpane/")
                .and_then(|s| s.split_once('-'))
                .is_some_and(|(task, snapshot)| digest(task, 12)
                    && uuid::Uuid::parse_str(snapshot).is_ok_and(|id| id.to_string() == snapshot))
            && summary::id(&plan.target)
            && match plan.step {
                Step::Branch => feature == Feature::Publish && plan.head.is_empty(),
                Step::Commit => feature == Feature::Publish && plan.head == plan.base,
                Step::Pull => feature == Feature::Publish && oid(&plan.head),
                Step::Merge =>
                    feature == Feature::Merge
                        && oid(&plan.head)
                        && summary::id(&plan.pull)
                        && plan.number > 0,
            }
            && summary::id(&plan.repository)
            && summary::id(&plan.account)
            && oid(&plan.base)
            && oid(&plan.tree)
            && digest(&plan.source, 64)
            && digest(&plan.proof, 64)
            && marker["proof"] == plan.proof
            && marker["source"] == plan.source
            && marker["repo"] == plan.repo
            && marker["branch"] == plan.branch
            && marker["step"] == raw["step"],
        Failure::Blocked
    );
    let check = || {
        ensure!(!app.is_draining(), Failure::Blocked);
        Ok(())
    };
    let data = inspect(
        &plan.repo,
        &plan.branch,
        Instant::now() + Duration::from_secs(8),
        &check,
    )?;
    ensure!(plan.applied(&data["repository"]), Failure::Blocked);
    Ok(Outcome::Applied)
}

#[cfg(test)]
#[test]
fn legacy_commit_needs_exact_branch_parent_tree_and_message() -> Result<()> {
    let branch = "agentpane/0123456789ab-00000000-0000-4000-8000-000000000001";
    let plan: Plan = serde_json::from_value(json!({
        "step":"commit","repo":"team/sample","repository":"node","branch":branch,
        "target":"main","base":"a".repeat(40),"head":"a".repeat(40),"tree":"b".repeat(40),
        "pull":"","number":0,"account":"developer","source":"c".repeat(64),"proof":"d".repeat(64)
    }))?;
    let mut remote = json!({"id":"node","nameWithOwner":"team/sample","ref":{"name":branch,
        "target":{"oid":"e".repeat(40),"tree":{"oid":plan.tree},"message":headline(branch),
        "parents":{"totalCount":1,"nodes":[{"oid":plan.base}]}}}});
    assert!(plan.applied(&remote));
    remote["ref"]["target"]["tree"]["oid"] = json!("f".repeat(40));
    assert!(!plan.applied(&remote));
    Ok(())
}
