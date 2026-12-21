//! Desktop project review. Only registered projects can supply guide content.
use crate::{store::Store, trip, workflow, workspace};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeSet, io::Read, path::Path, process::Stdio};

const GUIDE_COUNT: usize = 2048;
const TREE_BYTES: u64 = 64 * 1024 * 1024;

#[cfg(test)]
mod tests;

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    Folder {
        path: String,
    },
    Head {
        path: String,
    },
    NoteFile {
        project_id: String,
        base_revision: String,
        path: String,
    },
    Guides {
        project_id: String,
        base_revision: String,
        path: Option<String>,
    },
    TestSuggestions {
        project_id: String,
        base_revision: String,
    },
}

pub(super) fn read(store: &Store, request: Request) -> Result<Value> {
    let mut result = serde_json::to_value(&request)?;
    match &request {
        Request::Folder { path } | Request::Head { path } => {
            let path = Path::new(path);
            ensure!(path.is_absolute(), "Choose a project folder");
            // Selected ticket checks need identity and commit only. Avoid traversing
            // the working tree or reading uncommitted files on navigation.
            let review = result["kind"] == "folder";
            let inspected = if review {
                folder(path)
            } else {
                workspace::inspect_for_registration(path)
            };
            match inspected {
                Ok(project) => {
                    result["branch"] = json!(project.branch);
                    result["commit"] = json!(project.head);
                    result["identity"] = json!(project.identity);
                    if review {
                        result["supports_expected_head"] = json!(true);
                        result["dirty"] = json!(dirty(&project.root).ok());
                    }
                    result["problem"] = Value::Null;
                }
                Err(error) => {
                    result["problem"] = json!(if error.is::<workspace::NoCommit>() {
                        "no_commit"
                    } else if error.is::<workspace::GitlinksUnsupported>() {
                        "submodules"
                    } else {
                        "unreadable"
                    });
                }
            }
        }
        Request::NoteFile {
            project_id,
            base_revision,
            path,
        } => {
            crate::knowledge::check_note_file(store, project_id, base_revision, path)?;
            result["available"] = json!(true);
        }
        Request::Guides {
            project_id,
            base_revision,
            ..
        }
        | Request::TestSuggestions {
            project_id,
            base_revision,
        } => {
            ensure!(object_id(base_revision), "Invalid revision");
            let registered = || -> Result<(String, String)> {
                Ok(store.lock()?.query_row(
                    "SELECT repository_path,repository_identity FROM projects
                     WHERE id=?1 AND base_revision=?2 AND internal_purpose IS NULL",
                    [project_id, base_revision],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            };
            let binding = registered()?;
            let project = workspace::inspect_for_registration(Path::new(&binding.0))?;
            ensure!(project.identity == binding.1, "Project moved");
            if let Request::Guides { path, .. } = &request {
                guides(
                    &project.common_directory,
                    base_revision,
                    path.as_deref(),
                    &mut result,
                )?;
            } else {
                result["suggestions"] = test_suggestions(&project.common_directory, base_revision)?;
            }
            ensure!(registered()? == binding, "Project changed");
        }
    }
    Ok(result)
}

// Inspect only named, committed regular files. Never evaluate a manifest, shell
// fragment or build script to discover a test command.
fn test_suggestions(common: &Path, base: &str) -> Result<Value> {
    let output = workspace::read_only_git_command(common)?
        .env("GIT_DIR", common)
        .args([
            "ls-tree",
            "-z",
            "--full-tree",
            base,
            "--",
            "Package.swift",
            "Cargo.toml",
            "package.json",
            "package-lock.json",
            "gradlew",
            "build.gradle",
            "build.gradle.kts",
            "README.md",
            "go.mod",
        ])
        .output()?;
    ensure!(output.status.success(), "Could not read the saved project");
    let files: BTreeSet<_> = std::str::from_utf8(&output.stdout)?
        .split_terminator('\0')
        .filter_map(|row| row.split_once('\t'))
        .filter(|(mode, _)| mode.starts_with("100644 blob ") || mode.starts_with("100755 blob "))
        .map(|(_, name)| name)
        .collect();
    let mut suggestions = Vec::new();
    let mut add = |source: &str, command: &str, purpose: &str| {
        suggestions.push(json!({"source": source, "command": command, "purpose": purpose}));
    };
    if files.contains("Package.swift") {
        add("Package.swift", "swift test", "Run Swift package tests");
    }
    if files.contains("Cargo.toml") {
        add("Cargo.toml", "cargo test", "Run Rust tests");
    }
    if files.contains("go.mod") {
        add("go.mod", "go test ./...", "Test all Go packages");
    }
    let read_text = |name| {
        let data =
            workspace::committed_guides(common, base, &[name], workflow::MAX_GUIDANCE_FILE_BYTES)
                .ok()?
                .pop()?;
        String::from_utf8(data).ok()
    };
    if files.contains("package.json") && files.contains("package-lock.json") {
        if let Some(package) =
            read_text("package.json").and_then(|text| serde_json::from_str::<Value>(&text).ok())
        {
            if package["scripts"]["test"].as_str().is_some_and(|script| {
                !script.trim().is_empty()
                    && script.len() <= 256
                    && !script.contains(char::is_control)
                    && !sensitive(script)
                    && !script.contains("no test specified")
            }) {
                add(
                    "package.json",
                    "npm test",
                    "Run npm tests. Review the test script in package.json first.",
                );
            }
        }
    }
    if files.contains("gradlew")
        && files.contains("README.md")
        && (files.contains("build.gradle") || files.contains("build.gradle.kts"))
        && read_text("README.md").is_some_and(|text| {
            text.lines()
                .any(|line| line.trim().trim_matches('`') == "./gradlew test")
        })
    {
        add(
            "README.md",
            "./gradlew test",
            "Run the documented Gradle tests",
        );
    }
    Ok(Value::Array(suggestions))
}

fn folder(path: &Path) -> Result<workspace::RepositoryInfo> {
    let project = workspace::inspect_for_registration(path)?;
    workspace::require_no_gitlinks(&project.root, &[&project.head])?;
    Ok(project)
}

// Even status can launch clean/process filters. Override configured drivers
// for this one invocation. Smudged files may conservatively appear modified.
fn dirty(root: &Path) -> Result<bool> {
    Ok(!working_changes(root)?.is_empty())
}

pub(crate) fn working_changes(root: &Path) -> Result<Vec<u8>> {
    let filters = workspace::read_only_git_command(root)?
        .args([
            "config",
            "--includes",
            "--null",
            "--name-only",
            "--get-regexp",
            r"^filter\.",
        ])
        .output()?;
    ensure!(
        matches!(filters.status.code(), Some(0 | 1)),
        "Unknown filter configuration"
    );
    let mut command = workspace::read_only_git_command(root)?;
    let mut drivers = BTreeSet::new();
    for key in std::str::from_utf8(&filters.stdout)?.split_terminator('\0') {
        let (driver, _) = key
            .strip_prefix("filter.")
            .and_then(|s| s.rsplit_once('.'))
            .context("Missing filter name")?;
        ensure!(
            !driver.is_empty()
                && driver.len() <= 64
                && driver
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')),
            "Unsupported filter name"
        );
        if drivers.insert(driver) {
            ensure!(drivers.len() <= 64, "Too many filters");
            for option in ["clean=", "process=", "smudge=", "required=false"] {
                command.arg("-c").arg(format!("filter.{driver}.{option}"));
            }
        }
    }
    let status = command
        .args([
            "status",
            "--porcelain=v1",
            "--no-renames",
            "--ignore-submodules=all",
            "--untracked-files=all",
            "-z",
        ])
        .output()?;
    ensure!(status.status.success(), "Unknown local edits");
    Ok(status.stdout)
}

fn object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn guide_rank(path: &str) -> Option<(u8, usize, &str)> {
    if workflow::contained_relative_path(path, false).ok()? != path
        || path.starts_with('-')
        || path
            .split('/')
            .any(|part| part.starts_with('.') && part != ".github")
        || trip::is_secret_like(path)
    {
        return None;
    }
    let lower = path.to_ascii_lowercase();
    if ["password", "private_key", "api_key", "token."]
        .iter()
        .any(|s| lower.contains(s))
    {
        return None;
    }
    let rank = match lower.rsplit('/').next()? {
        "agents.md" | "claude.md" | "gemini.md" => 0,
        "readme.md" | "contributing.md" => 1,
        name if matches!(
            name.rsplit_once('.')?.1,
            "md" | "mdx" | "rst" | "txt" | "markdown"
        ) =>
        {
            2
        }
        _ => return None,
    };
    Some((rank, path.matches('/').count(), path))
}

fn guides(common: &Path, base: &str, selected: Option<&str>, result: &mut Value) -> Result<()> {
    if let Some(path) = selected {
        ensure!(guide_rank(path).is_some(), "Unsupported guide");
        let mut files =
            workspace::committed_guides(common, base, &[path], workflow::MAX_GUIDANCE_FILE_BYTES)?;
        let data = files.pop().context("Missing guide")?;
        ensure!(!data.contains(&0), "Not plain text");
        let content = String::from_utf8(data)?;
        ensure!(!sensitive(&content), "Private content");
        result["content"] = Value::String(content);
        return Ok(());
    }
    let mut child = workspace::read_only_git_command(common)?
        .env("GIT_DIR", common)
        .args(["ls-tree", "-rlz", "--full-tree", base, "--"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut bytes = Vec::new();
    let read = child
        .stdout
        .take()
        .context("No tree output")?
        .take(TREE_BYTES + 1)
        .read_to_end(&mut bytes);
    if read.is_err() || bytes.len() as u64 > TREE_BYTES {
        let _ = child.kill();
    }
    let status = child.wait()?;
    ensure!(
        read? as u64 <= TREE_BYTES && status.success(),
        "Cannot inspect project tree"
    );
    let mut candidates = BTreeSet::new();
    let mut truncated = false;
    for entry in bytes.split(|b| *b == 0) {
        let Ok(row) = std::str::from_utf8(entry) else {
            continue;
        };
        let Some((metadata, path)) = row.split_once('\t') else {
            continue;
        };
        let Some(key) = guide_rank(path) else {
            continue;
        };
        let mut parts = metadata.split_ascii_whitespace();
        if !matches!(parts.next(), Some("100644" | "100755")) || parts.next() != Some("blob") {
            continue;
        }
        let oid = parts.next().context("Missing file identity")?;
        let limit = workflow::MAX_GUIDANCE_FILE_BYTES;
        let size: usize = parts.next().context("Missing file size")?.parse()?;
        if size > limit || !object_id(oid) {
            continue;
        }
        candidates.insert(key);
        if candidates.len() > GUIDE_COUNT {
            candidates.pop_last();
            truncated = true;
        }
    }
    result["paths"] = json!(candidates
        .into_iter()
        .map(|(_, _, path)| path)
        .collect::<Vec<_>>());
    result["truncated"] = json!(truncated);
    Ok(())
}

fn sensitive(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "private key-----",
        "bearer ",
        "github_pat_",
        "ghp_",
        "sk-proj-",
        "sk-ant-",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
        || lower.lines().any(|line| {
            let Some((key, _)) = line.split_once(['=', ':']) else {
                return false;
            };
            let key = key.trim_end_matches([' ', '\t', '"', '\'']);
            [
                "api_key",
                "apikey",
                "api-key",
                "password",
                "token",
                "secret",
                "authorization",
                "cookie",
            ]
            .iter()
            .any(|name| key.ends_with(name))
        })
}
