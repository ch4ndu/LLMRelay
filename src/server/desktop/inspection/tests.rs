use super::*;
use axum::http::StatusCode;
use std::{fs, os::unix::fs::symlink};

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = workspace::workspace_git_command(root)?
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

#[test]
fn project_inspection_uses_the_registered_commit_and_never_runs_a_filter() -> Result<()> {
    let (root, app, _, _) = crate::server::web_operation_tests::server_test_application();
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("module"))?;
    let inspect = |path: &Path| {
        read(
            &app.store,
            Request::Folder {
                path: path.to_string_lossy().into(),
            },
        )
    };
    assert_eq!(inspect(&repo)?["problem"], "unreadable");
    git(&repo, &["init", "-q"])?;
    assert_eq!(inspect(&repo)?["problem"], "no_commit");
    for key in ["user.name", "user.email"] {
        let value = git(Path::new(env!("CARGO_MANIFEST_DIR")), &["config", key])?;
        git(&repo, &["config", key, &value])?;
    }
    fs::write(repo.join("AGENTS.md"), b"root instructions\r\n")?;
    fs::write(repo.join("module/AGENTS.md"), b"module instructions")?;
    fs::write(repo.join("module/README.md"), b"local context")?;
    fs::write(repo.join("secret.txt"), b"private")?;
    fs::write(repo.join("notes.md"), b"API_KEY = unrelated")?;
    fs::write(repo.join("binary.md"), b"one\0two")?;
    fs::write(repo.join("main.rs"), b"fn main() {}")?;
    fs::write(repo.join("Cargo.toml"), b"[workspace]")?;
    fs::write(repo.join("package-lock.json"), b"{}")?;
    fs::write(
        repo.join("package.json"),
        br#"{"scripts":{"test":"touch test-script-ran"}}"#,
    )?;
    symlink("Cargo.toml", repo.join("Package.swift"))?;
    fs::File::create(repo.join("large.txt"))?
        .set_len(workflow::MAX_GUIDANCE_FILE_BYTES as u64 + 1)?;
    symlink("AGENTS.md", repo.join("link.md"))?;
    git(&repo, &["add", "."])?;
    git(&repo, &["commit", "-qm", "Seed project inspection fixture"])?;
    let project = workspace::inspect(&repo)?;
    let current = inspect(&repo)?;
    assert_eq!(current["dirty"], false);
    assert_eq!(current["supports_expected_head"], true);
    assert_eq!(current["commit"], project.head);
    assert_eq!(current["branch"], json!(project.branch));
    assert_eq!(current["identity"], project.identity);
    assert_eq!(inspect(&repo.join("module"))?["problem"], "unreadable");
    let other = root.join("linked");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            "-q",
            other.to_str().context("Test path")?,
            "HEAD",
        ],
    )?;
    let linked = inspect(&other)?;
    assert_eq!(linked["identity"], current["identity"]);
    assert_eq!(linked["branch"], Value::Null);
    app.store.lock()?.execute(
        "UPDATE projects SET repository_path=?1, repository_identity=?2, base_revision=?3 WHERE id='project'",
        rusqlite::params![repo.to_str(), project.identity, project.head],
    )?;
    fs::write(repo.join("AGENTS.md"), b"newer commit")?;
    fs::write(repo.join("package.json"), b"{}")?;
    // An invalid replacement must not hide the registered UTF-8 source.
    fs::write(repo.join("main.rs"), [0xff])?;
    git(&repo, &["commit", "-qam", "Advance after registration"])?;
    let registered_head = || {
        read(
            &app.store,
            Request::Head {
                path: repo.to_string_lossy().into(),
            },
        )
    };
    let advanced = registered_head()?;
    assert_eq!(advanced["identity"], current["identity"]);
    assert_ne!(advanced["commit"], current["commit"]);
    assert_eq!(advanced["commit"], workspace::head(&repo)?);
    assert!(advanced.get("dirty").is_none());
    let moved = root.join("moved");
    fs::rename(&repo, &moved)?;
    assert_eq!(registered_head()?["problem"], "unreadable");
    fs::rename(&moved, &repo)?;
    git(&repo, &["replace", &project.head, "HEAD"])?;
    git(
        &repo,
        &["config", "filter.probe.clean", "touch filter-ran; cat"],
    )?;
    git(
        &repo,
        &[
            "config",
            "filter.probe.process",
            "touch process-ran; exit 1",
        ],
    )?;
    git(&repo, &["config", "filter.probe.required", "true"])?;
    fs::write(repo.join(".gitattributes"), "AGENTS.md filter=probe\n")?;
    fs::write(repo.join("AGENTS.md"), b"local work")?;
    assert_eq!(inspect(&repo)?["dirty"], true);
    git(&repo, &["config", "filter.unusual name.clean", "false"])?;
    assert_eq!(inspect(&repo)?["dirty"], Value::Null);
    git(&repo, &["config", "--unset", "filter.unusual name.clean"])?;
    let request = |path: Option<&str>| {
        json!({
            "kind":"guides", "project_id":"project", "base_revision":project.head, "path":path
        })
    };
    let preview = |path| read(&app.store, serde_json::from_value(request(path))?);
    let suggestions = |base: &str| {
        read(
            &app.store,
            Request::TestSuggestions {
                project_id: "project".into(),
                base_revision: base.into(),
            },
        )
    };
    let suggested = suggestions(&project.head)?;
    let rows = suggested["suggestions"].as_array().context("Commands")?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["command"], "cargo test");
    assert_eq!(rows[1]["command"], "npm test");
    assert_eq!(rows[1]["source"], "package.json");
    assert!(!repo.join("test-script-ran").exists());
    assert!(suggestions(&workspace::head(&repo)?).is_err());
    let note = |path: &str, commit: &str| {
        read(
            &app.store,
            Request::NoteFile {
                project_id: "project".into(),
                base_revision: commit.into(),
                path: path.into(),
            },
        )
    };
    let source = note("main.rs", &project.head)?;
    assert_eq!(source["available"], true);
    assert!(source.get("content").is_none());
    assert!(note("main.rs", &workspace::head(&repo)?).is_err());
    for path in ["link.md", "large.txt", ".gitattributes", "../main.rs"] {
        assert!(note(path, &project.head).is_err());
    }
    let list = preview(None)?;
    let paths = list["paths"].as_array().context("Missing guides")?;
    assert_eq!(paths[0], "AGENTS.md");
    assert_eq!(paths[1], "module/AGENTS.md");
    assert_eq!(list["truncated"], false);
    assert_eq!(
        preview(Some("AGENTS.md"))?["content"],
        "root instructions\r\n"
    );
    assert_eq!(
        preview(Some("module/AGENTS.md"))?["content"],
        "module instructions"
    );
    for path in [
        "large.txt",
        "secret.txt",
        "link.md",
        "main.rs",
        ".git/config",
        "../AGENTS.md",
        "*.md",
    ] {
        assert!(!paths.contains(&json!(path)));
        assert!(preview(Some(path)).is_err());
    }
    for path in ["notes.md", "binary.md"] {
        assert!(preview(Some(path)).is_err());
    }
    let save = |identity, path: &str| {
        workflow::committed_guidance(
            repo.to_str().context("Test path")?,
            identity,
            &project.head,
            &[path.into()],
        )
    };
    use sha2::{Digest, Sha256};
    let saved = save(&project.identity, "AGENTS.md")?;
    assert_eq!(
        saved[0]["sha256"],
        hex::encode(Sha256::digest(b"root instructions\r\n"))
    );
    assert!(save("git:other", "AGENTS.md").is_err());
    for path in ["link.md", "large.txt", "*.md"] {
        assert!(save(&project.identity, path).is_err());
    }
    assert!(!repo.join("filter-ran").try_exists()?);
    assert!(!repo.join("process-ran").try_exists()?);
    git(&repo, &["config", "--remove-section", "filter.probe"])?;
    git(&repo, &["replace", "-d", &project.head])?;
    let post = |body| {
        super::super::dispatch(
            &app,
            &[],
            crate::control::DesktopRequest {
                incarnation: app.service_boot_id().into(),
                method: "POST".into(),
                path: "/api/project-inspection".into(),
                body,
            },
        )
        .status()
    };
    assert_eq!(post(request(None)), StatusCode::OK);
    let mut stale = request(None);
    stale["base_revision"] = json!(git(&repo, &["rev-parse", "HEAD"])?);
    assert_eq!(post(stale), StatusCode::CONFLICT);
    app.store.lock()?.execute(
        "UPDATE projects SET repository_identity='git:elsewhere'",
        [],
    )?;
    assert_eq!(post(request(Some("AGENTS.md"))), StatusCode::CONFLICT);
    git(
        &repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            &project.head,
            "dependency",
        ],
    )?;
    assert_eq!(inspect(&repo)?["problem"], "submodules");
    git(&repo, &["commit", "-qm", "Record dependency"])?;
    git(
        &repo,
        &["update-index", "--force-remove", "--", "dependency"],
    )?;
    assert_eq!(inspect(&repo)?["problem"], "submodules");
    drop(app);
    fs::remove_dir_all(root)?;
    Ok(())
}
