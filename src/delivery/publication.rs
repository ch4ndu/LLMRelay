use super::*;
use crate::snapshot::comparison::delivery::move_index;
use std::io::Write;

pub(super) mod combined;

const INDEX_LIMIT: u64 = 16 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub(super) struct Index {
    before: String,
    after: String,
    original: (u64, u64),
    lock: (u64, u64),
}

fn identity(path: &Path) -> Result<(u64, u64)> {
    let m = fs::symlink_metadata(path)?;
    ensure!(
        m.is_file() && m.nlink() == 1 && m.uid() == unsafe { libc::geteuid() },
        "Unsafe index file."
    );
    Ok((m.dev(), m.ino()))
}

fn save(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

impl Index {
    pub(super) fn original_key(admin: &Path) -> Result<String> {
        let index = admin.join("index");
        json_hash(&(identity(&index)?, digest(&regular(&index, INDEX_LIMIT)?)))
    }

    pub(super) fn for_round(admin: &Path, root: &Path, dir: &Path, expected: &str) -> Result<Self> {
        let index = admin.join("index");
        let original = identity(&index)?;
        let before = regular(&index, INDEX_LIMIT)?;
        ensure!(
            json_hash(&(original, digest(&before)))? == expected,
            "The task index changed after capture."
        );
        let after = regular(&root.join(".git/index"), INDEX_LIMIT)?;
        for image in [&before, &after] {
            ensure!(
                image.len() >= 32
                    && &image[..4] == b"DIRC"
                    && matches!(&image[4..8], b"\0\0\0\x02" | b"\0\0\0\x03"),
                "Resolve the unsupported task index before review."
            );
        }
        let next = dir.join("index-next");
        for (path, bytes) in [
            (dir.join("index-before"), &before),
            (dir.join("index-after"), &after),
            (next.clone(), &after),
        ] {
            if path.try_exists()? {
                ensure!(
                    regular(&path, INDEX_LIMIT)?.as_slice() == bytes.as_slice(),
                    "The task index backup changed."
                );
            } else {
                save(&path, bytes)?;
            }
        }
        fs::File::open(dir)?.sync_all()?;
        Ok(Self {
            before: digest(&before),
            after: digest(&after),
            original,
            lock: identity(&next)?,
        })
    }

    fn matches(&self, path: &Path, new: bool) -> Result<bool> {
        let (inode, hash) = if new {
            (self.lock, &self.after)
        } else {
            (self.original, &self.before)
        };
        Ok(identity(path)? == inode && digest(&regular(path, INDEX_LIMIT)?) == *hash)
    }

    fn guard(&self, git: &Path, dir: &Path) -> Result<()> {
        ensure!(
            self.matches(&git.join("index.lock"), true)?
                && self.matches(&git.join("index"), false)?
                && digest(&regular(&dir.join("index-before"), INDEX_LIMIT)?) == self.before
                && digest(&regular(&dir.join("index-after"), INDEX_LIMIT)?) == self.after,
            "The reserved index or its backup changed. Preserve the lock for recovery."
        );
        Ok(())
    }

    pub(super) fn pending(&self, git: &Path, dir: &Path) -> Result<()> {
        let saved = dir.join("index-displaced");
        if !saved.try_exists()? {
            return self.guard(git, dir);
        }
        let index = git.join("index");
        let lock = git.join("index.lock");
        ensure!(
            self.matches(&saved, false)?
                && if index.try_exists()? {
                    self.matches(&index, true)? && !lock.try_exists()?
                } else {
                    self.matches(&lock, true)?
                },
            "The index changed during publication."
        );
        Ok(())
    }

    pub(super) fn finish(
        &self,
        git: &Path,
        dir: &Path,
        mut guard: impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        let saved = dir.join("index-displaced");
        let lock = git.join("index.lock");
        let index = git.join("index");
        if !saved.try_exists()? {
            self.guard(git, dir)?;
            guard("Save original index")?;
            self.guard(git, dir)?;
            move_index(git, "index", dir, "index-displaced")?;
        }
        ensure!(
            self.matches(&saved, false)?,
            "The displaced index changed. Keep both versions."
        );
        if !index.try_exists()? {
            ensure!(
                self.matches(&lock, true)?,
                "The index lock is no longer owned by this delivery."
            );
            guard("Install reviewed index")?;
            ensure!(
                self.matches(&lock, true)? && self.matches(&saved, false)?,
                "An index file changed before replacement."
            );
            move_index(git, "index.lock", git, "index")?;
        }
        ensure!(
            self.matches(&index, true)? && !lock.try_exists()?,
            "Verify the published index."
        );
        Ok(())
    }
}
