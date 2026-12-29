use super::*;
use crate::{delivery, snapshot, store::json_hash};
use anyhow::ensure;
use std::{collections::BTreeMap, ffi::OsStr, os::unix::ffi::OsStrExt};

pub(crate) struct Files {
    root: PathBuf,
    pins: CandidateFiles,
    pub content: String,
}

impl Files {
    // The tree owner supplies a private, Git-free materialization. Bind every
    // name, including scripts outside the configured relevant inputs.
    pub(crate) fn capture(root: &Path, allowed: &impl Fn() -> bool) -> Result<Self> {
        ensure!(allowed(), "Combined inspection stopped.");
        ensure!(
            root.is_absolute() && root.canonicalize()? == root,
            "Invalid check folder."
        );
        let mut pins = CandidateFiles::default();
        let mut pending = vec![root.to_owned()];
        let mut entries = BTreeMap::new();
        let mut remaining = snapshot::SNAPSHOT_LIMIT;
        let deadline = Instant::now() + Duration::from_secs(30);
        while let Some(path) = pending.pop() {
            let mut dir = candidate_directory(&path)?;
            let fd = dir.as_raw_fd();
            let mut directory = CandidateDirectory {
                stamp: CheckPath::from_stat(fstat(fd)?),
                entries: BTreeMap::new(),
            };
            for item in dir.iter() {
                let item = item?;
                let bytes = item.file_name().to_bytes();
                if matches!(bytes, b"." | b"..") {
                    continue;
                }
                if entries.len() % 256 == 0 {
                    ensure!(allowed(), "Combined inspection stopped.");
                }
                let name = OsStr::from_bytes(bytes);
                let child = path.join(name);
                let relative = child
                    .strip_prefix(root)?
                    .to_str()
                    .context("Invalid check path.")?;
                ensure!(
                    delivery::safe_path(relative)
                        && entries.len() < 250_000
                        && Instant::now() < deadline,
                    "Unsupported path or combined tree exceeds inspection limits."
                );
                let stat = fstatat(Some(fd), name, AtFlags::AT_SYMLINK_NOFOLLOW)?;
                let stamp = CheckPath::from_stat(stat);
                let hash = match stat.st_mode & libc::S_IFMT {
                    libc::S_IFDIR => {
                        pending.push(child.clone());
                        None
                    }
                    libc::S_IFREG => {
                        remaining = remaining
                            .checked_sub(stamp.length)
                            .context("Combined tree exceeds 100 MiB.")?;
                        let bytes = delivery::regular(&child, stamp.length)?;
                        Some(hex::encode(sha2::Sha256::digest(bytes)))
                    }
                    _ => bail!("Unsupported entry in combined tree."),
                };
                entries.insert(relative.to_owned(), (stamp.mode, hash));
                directory.entries.insert(name.to_owned(), Some(stamp));
            }
            pins.checkout.insert(path, directory);
        }
        ensure!(allowed(), "Combined inspection stopped.");
        pins.verify()?;
        Ok(Self {
            root: root.to_owned(),
            pins,
            content: json_hash(&entries)?,
        })
    }

    pub(crate) fn verify(&self) -> Result<()> {
        self.pins.verify()
    }

    pub(crate) fn prepare(&mut self, command: SelectedCommand<'_>) -> Result<(CheckSpec, String)> {
        require_local_check(
            command.executable.as_deref(),
            command.arguments,
            command.shell.as_deref(),
        )?;
        ensure!(
            Path::new(command.workspace) == self.root,
            "Wrong check folder."
        );
        let (spec, inputs) = selected_check_spec(&command)?;
        validate_spec(&spec)?;
        let executable = &spec.executable;
        ensure!(
            matches!(executable.parent(), Some(dir) if dir == Path::new("/bin") || dir == Path::new("/usr/bin"))
                && executable.canonicalize()? == *executable,
            "This program is unavailable in the private Mac sandbox."
        );
        let stamp = CheckPath::read(executable, false)?;
        ensure!(
            stamp.owner == 0 && stamp.mode & 0o022 == 0,
            "Check the program owner."
        );
        self.pins.names.insert(executable.clone(), Some(stamp));
        let program = hex::encode(sha2::Sha256::digest(snapshot::read_snapshot_file(
            executable,
        )?));
        let hash = json_hash(&(&spec, inputs, program, &self.content))?;
        Ok((spec, hash))
    }

    pub(crate) fn command(&self, spec: &CheckSpec) -> Result<Command> {
        executable_ready(Path::new("/usr/bin/sandbox-exec"))?;
        let mut cmd = crate::workspace::setup::check_command(&self.root, &spec.executable)?;
        configure_check_environment(&mut cmd, true);
        cmd.current_dir(self.root.join(&spec.cwd))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .args(&spec.arguments);
        Ok(cmd)
    }
}
