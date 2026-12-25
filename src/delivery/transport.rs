use super::*;
use std::process::Command as Process;

pub(super) enum Push {
    Sent,
    Rejected,
    NotSent,
}

const TRANSFER: Duration = Duration::from_secs(300);
const HELPER: &str = r#"credential.https://github.com.helper=!HOME="$AGENTPANE_GH_HOME" GH_CONFIG_DIR="$AGENTPANE_GH_CONFIG" "$AGENTPANE_GH_BIN" auth git-credential"#;

pub(super) struct Transport {
    pub git: git::Git,
    pub root: PathBuf,
    pub repository: String,
    pub gh: PathBuf,
    pub pin: String,
    pub config: PathBuf,
    #[cfg(test)]
    pub bare: Option<PathBuf>,
    #[cfg(test)]
    pub simulated: Option<fn(&Path, &str, Option<&Value>) -> Result<Value>>,
    pub _scratch: Scratch,
}

impl Transport {
    pub fn new(repo: &RepositoryInfo, paths: &InstancePaths, repository: &str) -> Result<Self> {
        ensure!(valid_repository(repository), "Choose a GitHub repository.");
        let dir = paths
            .artifacts
            .join(format!("publication-{}", Uuid::new_v4()));
        journal::directory(&dir)?;
        let scratch = Scratch(dir.clone());
        ensure!(dir.canonicalize()? == dir, "Review private storage.");
        let root = dir.join("tree");
        journal::directory(&root)?;
        journal::directory(&dir.join("home"))?;
        let git = git::Git::inspect(repo, &dir, None)?;
        #[cfg(not(test))]
        ensure!(
            git.trusted_transport(),
            "Use a trusted installed Git client for publication."
        );
        #[cfg(test)]
        let bare = paths.artifacts.join("publication-fixture.git");
        #[cfg(test)]
        ensure!(
            bare.canonicalize()? == bare && bare.join("HEAD").is_file(),
            "Missing disposable remote."
        );
        #[cfg(test)]
        let (gh, pin, config) = (PathBuf::new(), String::from("fixture"), PathBuf::new());
        #[cfg(not(test))]
        let (gh, pin, config) = Self::installed_cli()?;
        git.run(
            &root,
            &["init", "-q", "--template=", "--initial-branch=publication"],
        )?;
        Ok(Self {
            git,
            root,
            repository: repository.into(),
            gh,
            pin,
            config,
            _scratch: scratch,
            #[cfg(test)]
            bare: Some(bare),
            #[cfg(test)]
            simulated: Some(remote_tests::fixture_api),
        })
    }

    #[cfg(not(test))]
    fn installed_cli() -> Result<(PathBuf, String, PathBuf)> {
        let gh = ["/opt/homebrew/bin/gh", "/usr/local/bin/gh", "/usr/bin/gh"]
            .iter()
            .map(Path::new)
            .find(|p| p.is_file())
            .context("Install GitHub CLI and sign in to publish.")?
            .canonicalize()?;
        let (meta, pin) = git::inspect_binary(&gh)?;
        ensure!(
            (meta.uid() == 0 || meta.uid() == unsafe { libc::geteuid() })
                && gh.to_str().is_some_and(|s| s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/.-_".contains(&b)))
                && (gh.starts_with("/opt/homebrew")
                    || gh.starts_with("/usr/local")
                    || gh == Path::new("/usr/bin/gh")),
            "Review the GitHub CLI installation."
        );
        let home = PathBuf::from(std::env::var_os("HOME").context("Missing account folder.")?);
        let config = home.join(".config/gh");
        ensure!(
            config.is_absolute() && config.canonicalize()? == config,
            "Sign in with GitHub CLI first."
        );
        Ok((gh, pin, config))
    }

    fn environment(&self, cmd: &mut Process) -> Result<()> {
        ensure!(!cfg!(test), "Live publication is disabled in tests.");
        ensure!(
            self.config.canonicalize()? == self.config
                && self.gh.canonicalize()? == self.gh
                && git::inspect_binary(&self.gh)?.1 == self.pin,
            "GitHub CLI changed."
        );
        cmd.env("GH_HOST", "github.com")
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1")
            .env("PATH", "/usr/bin:/bin");
        Ok(())
    }

    pub(super) fn account(&self, cmd: &mut Process, helper: bool) -> Result<()> {
        let home = self
            .config
            .parent()
            .and_then(Path::parent)
            .context("Missing GitHub CLI account directory.")?;
        ensure!(
            home.is_absolute() && home.join(".config/gh") == self.config,
            "Review GitHub CLI sign-in."
        );
        if helper {
            // Only the fixed helper expands these values, never Git's own HOME.
            cmd.env("AGENTPANE_GH_HOME", home)
                .env("AGENTPANE_GH_CONFIG", &self.config)
                .env("AGENTPANE_GH_BIN", &self.gh)
                .args(["-c", HELPER]);
        } else {
            cmd.env("HOME", home).env("GH_CONFIG_DIR", &self.config);
        }
        Ok(())
    }

    pub fn api(&self, endpoint: &str, allowed: &dyn Fn() -> bool) -> Result<Value> {
        self.response(endpoint, None, &mut git::Launch::default(), allowed)?
            .context("Missing GitHub response.")
    }

    pub fn response(
        &self,
        endpoint: &str,
        input: Option<&Value>,
        launch: &mut git::Launch<'_>,
        allowed: &dyn Fn() -> bool,
    ) -> Result<Option<Value>> {
        #[cfg(test)]
        if let Some(simulated) = self.simulated {
            launch.run(|| Ok(()))?;
            return simulated(
                self.bare.as_deref().context("Missing fixture.")?,
                endpoint,
                input,
            )
            .map(Some);
        }
        let mut cmd = self.git.private(&self.root, &self.gh);
        self.environment(&mut cmd)?;
        self.account(&mut cmd, false)?;
        cmd.args([
            "api",
            "--hostname",
            "github.com",
            "--method",
            if input.is_some() { "POST" } else { "GET" },
        ]);
        let data = if let Some(value) = input {
            cmd.args(["--include", "--input", "-"]);
            serde_json::to_vec(value)?
        } else {
            Vec::new()
        };
        let (success, bytes) = git::capture_while(
            cmd.arg(endpoint),
            &self.root,
            &data,
            2 * 1024 * 1024,
            Duration::from_secs(20),
            allowed,
            launch,
        )
        .context("Check GitHub CLI sign-in and repository access.")?;
        if input.is_none() {
            ensure!(success, "Check GitHub CLI sign-in and repository access.");
            return Ok(Some(serde_json::from_slice(&bytes)?));
        }
        Self::creation_reply(success, &bytes)
    }

    pub(super) fn creation_reply(success: bool, bytes: &[u8]) -> Result<Option<Value>> {
        let reply = std::str::from_utf8(bytes)?;
        let status = reply
            .lines()
            .next()
            .filter(|line| line.starts_with("HTTP/"))
            .and_then(|line| line.split_ascii_whitespace().nth(1));
        let (_, body) = reply
            .split_once("\r\n\r\n")
            .or_else(|| reply.split_once("\n\n"))
            .context("Missing GitHub response.")?;
        let value: Value = serde_json::from_str(body)?;
        if !success
            && matches!(status, Some("401" | "403" | "422"))
            && value.is_object()
            && value.get("data").is_none()
        {
            return Ok(None);
        }
        ensure!(
            status == Some("200") && (success || value.get("errors").is_some()),
            "GitHub did not confirm the request. Refresh the pull request."
        );
        Ok(Some(value))
    }

    pub fn url(&self) -> String {
        format!("https://github.com/{}.git", self.repository)
    }

    fn remote(&self, args: &[&str], refs: &[&str], allowed: impl Fn() -> bool) -> Result<Vec<u8>> {
        let (success, bytes) =
            self.remote_output(args, refs, allowed, &mut git::Launch::default())?;
        ensure!(
            success,
            "GitHub did not confirm the requested Git operation."
        );
        Ok(bytes)
    }

    fn remote_output(
        &self,
        args: &[&str],
        refs: &[&str],
        allowed: impl Fn() -> bool,
        launch: &mut git::Launch<'_>,
    ) -> Result<(bool, Vec<u8>)> {
        let mut cmd = self.git.private_git(&self.root)?;
        cmd.args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "credential.helper=",
            "-c",
            "http.followRedirects=false",
            "-c",
            "fetch.fsckObjects=true",
            "-c",
            "protocol.version=2",
            "-c",
            "push.followTags=false",
            "-c",
            "gc.auto=0",
        ]);
        #[cfg(test)]
        let destination = self.bare.clone().context("Missing disposable remote.")?;
        #[cfg(test)]
        cmd.env("GIT_ALLOW_PROTOCOL", "file");
        #[cfg(not(test))]
        let destination = {
            self.environment(&mut cmd)?;
            self.account(&mut cmd, true)?;
            cmd.env("GIT_ALLOW_PROTOCOL", "https");
            self.url()
        };
        let timeout = match args.first().copied() {
            Some("push" | "fetch") => TRANSFER,
            Some("ls-remote") => Duration::from_secs(20),
            _ => bail!("Unsupported publication operation."),
        };
        git::capture_while(
            cmd.args(args).arg(destination).args(refs),
            &self.root,
            &[],
            128 * 1024 * 1024,
            timeout,
            allowed,
            launch,
        )
        .context("GitHub did not confirm the requested Git operation.")
    }

    #[cfg(test)]
    pub fn refs(&self, target: &str, branch: &str) -> Result<(String, Option<String>)> {
        self.refs_while(target, branch, &|| true)
    }

    pub fn refs_while(
        &self,
        target: &str,
        branch: &str,
        allowed: &dyn Fn() -> bool,
    ) -> Result<(String, Option<String>)> {
        ensure!(
            workspace::branch::valid(target) && task_branch(branch),
            "Invalid branch."
        );
        let a = format!("refs/heads/{target}");
        let b = format!("refs/heads/{branch}");
        let out = self.remote(&["ls-remote", "--refs"], &[&a, &b], allowed)?;
        let mut base = None;
        let mut head = None;
        for line in std::str::from_utf8(&out)?.lines() {
            let (id, name) = line.split_once('\t').context("Missing ref.")?;
            ensure!(oid(id), "Invalid remote object.");
            let slot = if name == a {
                &mut base
            } else {
                ensure!(name == b, "Unexpected remote ref.");
                &mut head
            };
            ensure!(slot.replace(id.to_owned()).is_none(), "Ambiguous branch.");
        }
        Ok((
            base.context("The selected starting branch is missing on GitHub.")?,
            head,
        ))
    }

    pub fn fetch(
        &self,
        target: &str,
        head: &str,
        base: &str,
        allowed: impl Fn() -> bool,
    ) -> Result<()> {
        ensure!(
            oid(head) && oid(base) && workspace::branch::valid(target),
            "Invalid base."
        );
        self.remote(
            &[
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                "--no-auto-maintenance",
            ],
            &[&format!("refs/heads/{target}:refs/heads/target")],
            allowed,
        ).context("Check GitHub access and target history. Fetch allows 300 seconds and 128 MiB per Git file.")?;
        ensure!(
            self.git
                .run(&self.root, &["rev-parse", "refs/heads/target"])?
                == format!("{head}\n").as_bytes(),
            "The target moved. Refresh."
        );
        self.git
            .run(&self.root, &["merge-base", "--is-ancestor", base, head])
            .context("The starting commit is missing from GitHub. Keep this task local.")?;
        Ok(())
    }

    pub fn import(&self, repo: &RepositoryInfo, base: &str, head: &str) -> Result<()> {
        let objects = repo.common_directory.join("objects");
        ensure!(
            oid(base)
                && oid(head)
                && objects.canonicalize()? == objects
                && !objects.as_os_str().as_encoded_bytes().contains(&b':')
                && !objects.join("info/alternates").try_exists()?
                && !repo.common_directory.join("info/grafts").try_exists()?,
            "Review the local Git object store."
        );
        let mut pack = self.git.private_git(&self.root)?;
        pack.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects).args([
            "pack-objects",
            "--stdout",
            "--revs",
            "--no-reuse-delta",
            "--no-reuse-object",
            "--threads=1",
        ]);
        let bytes = git::output(
            &mut pack,
            &self.root,
            format!("{head}\n^{base}\n").as_bytes(),
            128 * 1024 * 1024,
        )
        .context(
            "Keep the task local if its outgoing history cannot fit in a pack below 128 MiB.",
        )?;
        git::output(
            self.git
                .private_git(&self.root)?
                .args(["unpack-objects", "--strict", "-q"]),
            &self.root,
            &bytes,
            128 * 1024 * 1024,
        )?;
        Ok(())
    }

    pub fn push(
        &self,
        branch: &str,
        head: &str,
        old: Option<&str>,
        allowed: impl Fn() -> bool,
        gate: Option<&git::Gate<'_>>,
    ) -> Result<Push> {
        ensure!(oid(head) && task_branch(branch), "Invalid task branch.");
        if let Some(previous) = old {
            ensure!(
                oid(previous) && previous != head,
                "Review a changed revision."
            );
            if self
                .git
                .run(&self.root, &["merge-base", "--is-ancestor", previous, head])
                .is_err()
            {
                return Ok(Push::NotSent);
            }
        }
        let reference = format!("refs/heads/{branch}");
        let mut launch = git::Launch {
            gate,
            started: false,
        };
        let result = self.remote_output(
            &[
                "push",
                "--porcelain",
                "--no-follow-tags",
                "--recurse-submodules=no",
                &format!("--force-with-lease={reference}:{}", old.unwrap_or_default()),
            ],
            &[&format!("{head}:{reference}")],
            allowed,
            &mut launch,
        );
        if !launch.started {
            return Ok(Push::NotSent);
        }
        let (success, report) = result?;
        let expected = if old.is_some() { " " } else { "*" };
        let mut updates = std::str::from_utf8(&report)?
            .lines()
            .filter(|line| line.contains('\t'));
        let line = updates.next().context("Missing push confirmation.")?;
        ensure!(updates.next().is_none(), "Unexpected ref update.");
        if !success
            && line
                .strip_prefix(&format!("!\t{head}:{reference}\t"))
                .is_some_and(|status| {
                    status.starts_with("[remote rejected]") || status.starts_with("[rejected]")
                })
        {
            return Ok(Push::Rejected);
        }
        ensure!(
            success
                && line.starts_with(&format!("{expected}\t"))
                && line.contains(&format!(":{reference}\t")),
            "The remote update was not confirmed."
        );
        Ok(Push::Sent)
    }
}
