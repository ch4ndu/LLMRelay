//! Filename discovery inside the checkout of an authenticated AGY workflow role.
use anyhow::{ensure, Context, Result};
use nix::{
    dir::{Dir, Type},
    fcntl::OFlag,
    sys::stat::Mode,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    os::fd::AsRawFd,
    path::{Component, Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    directory: String,
    #[serde(default)]
    after: Option<String>,
}

pub(crate) fn query(tool: &str, args: &Value) -> Result<Option<Query>> {
    if matches!(tool, "context" | "context_index") && args.get("directory").is_some() {
        return Ok(Some(serde_json::from_value(args.clone())?));
    }
    Ok(None)
}

pub(crate) fn visible(checkout: &Path, path: &Path, protected: &[PathBuf]) -> bool {
    let Ok(relative) = path.strip_prefix(checkout) else {
        return false;
    };
    let reserved = relative
        .iter()
        .next()
        .and_then(|part| part.to_str())
        .is_some_and(|first| {
            [".git", ".agents", ".gemini"]
                .iter()
                .any(|name| first.eq_ignore_ascii_case(name))
        });
    !reserved && !protected.iter().any(|root| path.starts_with(root))
}

pub(crate) fn open(checkout: &Path) -> Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    Ok(std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(checkout)?)
}

pub(crate) fn list(
    root: &std::fs::File,
    checkout: &Path,
    protected: &[PathBuf],
    query: Query,
) -> Result<Value> {
    const PAGE: usize = 24;
    let relative = Path::new(&query.directory);
    ensure!(
        query.directory.len() <= 4096 && !relative.is_absolute(),
        "Use a checkout-relative directory"
    );
    let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let mut parent = checkout.to_owned();
    let mut dir = Dir::openat(Some(root.as_raw_fd()), ".", flags, Mode::empty())?;
    let mut remaining = 65536usize;
    let mut charge = || -> Result<()> {
        remaining = remaining
            .checked_sub(1)
            .context("Directory scan limit reached. Choose a narrower checkout directory.")?;
        Ok(())
    };
    if query.directory != "." {
        ensure!(!query.directory.is_empty(), "Use . for the checkout root");
        for part in relative.components() {
            let Component::Normal(name) = part else {
                anyhow::bail!("Invalid checkout directory")
            };
            parent.push(name);
            ensure!(
                visible(checkout, &parent, protected),
                "Directory is protected"
            );
            // Require the actual filename to avoid alternate spellings on macOS.
            let name = name.to_str().context("Directory needs a UTF-8 name")?;
            let mut found = false;
            for entry in dir.iter() {
                charge()?;
                let entry = entry?;
                if entry.file_name().to_bytes() == name.as_bytes()
                    && entry.file_type() == Some(Type::Directory)
                {
                    found = true;
                    break;
                }
            }
            ensure!(found, "Directory is unavailable");
            dir = Dir::openat(Some(dir.as_raw_fd()), name, flags, Mode::empty())?;
        }
    }
    let parent_fd = dir.as_raw_fd();
    let mut names = BTreeMap::new();
    for entry in dir.iter() {
        charge()?;
        let entry = entry?;
        let Ok(name) = entry.file_name().to_str() else {
            continue;
        };
        if matches!(name, "." | "..")
            || name.chars().any(char::is_control)
            || query.after.as_deref().is_some_and(|after| name <= after)
            || !visible(checkout, &parent.join(name), protected)
        {
            continue;
        }
        let kind = match entry.file_type() {
            Some(Type::Directory) => "directory",
            Some(Type::File) => {
                let Ok(stat) = nix::sys::stat::fstatat(
                    Some(parent_fd),
                    entry.file_name(),
                    nix::fcntl::AtFlags::AT_SYMLINK_NOFOLLOW,
                ) else {
                    continue;
                };
                if stat.st_nlink != 1 || stat.st_mode & libc::S_IFMT != libc::S_IFREG {
                    continue;
                }
                "file"
            }
            _ => continue,
        };
        names.insert(name.to_owned(), kind);
        if names.len() > PAGE + 1 {
            names.pop_last();
        }
    }
    let more = names.len() > PAGE;
    if more {
        names.pop_last();
    }
    let after = if more {
        names.last_key_value().map(|(name, _)| name.clone())
    } else {
        None
    };
    Ok(json!({"directory":query.directory,"entries":names,"next_after":after}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};
    #[test]
    fn directory_discovery_pages_only_the_assigned_visible_entries() -> Result<()> {
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&root)?;
        let test = || -> Result<()> {
            let protected = vec![root.join(".agents")];
            fs::create_dir(&protected[0])?;
            fs::create_dir(root.join("source"))?;
            fs::create_dir(root.join(".GiT"))?;
            let reserved = root.join(".gemini");
            symlink(&protected[0], &reserved)?;
            fs::remove_file(&reserved)?;
            fs::create_dir(&reserved)?;
            fs::write(root.join("source/feature.rs"), "example")?;
            fs::write(protected[0].join("private"), "protected")?;
            symlink(&protected[0], root.join("alias"))?;
            fs::hard_link(protected[0].join("private"), root.join("linked"))?;
            for i in 0..25 {
                fs::write(root.join(format!("{i:02}")), "")?;
            }
            let handle = open(&root)?;
            let page = |directory: &str, after: Option<&str>| {
                list(
                    &handle,
                    &root,
                    &protected,
                    Query {
                        directory: directory.to_owned(),
                        after: after.map(str::to_owned),
                    },
                )
            };
            let first = page(".", None)?;
            assert_eq!(first["entries"].as_object().unwrap().len(), 24);
            let rest = page(".", first["next_after"].as_str())?;
            assert_eq!(rest["entries"], json!({"24":"file","source":"directory"}));
            assert!(rest["next_after"].is_null());
            assert_eq!(
                page("source", None)?["entries"],
                json!({"feature.rs":"file"})
            );
            for denied in [".agents", ".GiT", ".gemini", "alias", "source/..", "/"] {
                assert!(page(denied, None).is_err());
            }
            let moved = root.with_extension("original");
            fs::rename(&root, &moved)?;
            fs::create_dir(&root)?;
            fs::write(root.join("replacement"), "different checkout")?;
            let bound = page("source", None);
            fs::remove_dir_all(&root)?;
            fs::rename(moved, &root)?;
            assert_eq!(bound?["entries"], json!({"feature.rs":"file"}));
            Ok(())
        }();
        fs::remove_dir_all(root)?;
        test
    }
}
