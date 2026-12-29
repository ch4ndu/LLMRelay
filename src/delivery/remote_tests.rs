use super::*;
use crate::snapshot::gitlink_tests::git;
use journal::Record;
use transport::Transport;

const PR_ID: u64 = 9_007_199_254_740_993;

#[test]
fn publication_rejects_ambiguous_destinations_and_checkout_requests() {
    for invalid in [
        json!(PR_ID),
        json!("0"),
        json!("01"),
        json!("+1"),
        json!("1.0"),
        json!("9223372036854775808"),
        json!("18446744073709551616"),
    ] {
        assert!(github::pull_id(&invalid).is_err());
    }
    assert!(
        Transport::creation_reply(false, b"HTTP/2.0 422 Unprocessable Entity\r\n\r\n{}")
            .unwrap()
            .is_none()
    );
    assert!(
        Transport::creation_reply(false, b"HTTP/2.0 503 Service Unavailable\r\n\r\n{}").is_err()
    );
    assert!(Transport::creation_reply(true, b"HTTP/2.0 201 Created\r\n\r\n").is_err());
    assert!(Transport::creation_reply(
        false,
        b"HTTP/2.0 403 Forbidden\r\n\r\n{\"data\":{\"mergePullRequest\":{}}}"
    )
    .is_err());
    assert!(Transport::creation_reply(
        false,
        b"HTTP/2.0 200 OK\r\n\r\n{\"data\":null,\"errors\":[{\"type\":\"FORBIDDEN\"}]}"
    )
    .unwrap()
    .is_some());
    assert_eq!(
        Transport::creation_reply(true, b"HTTP/2.0 200 OK\r\n\r\n{\"number\":3}").unwrap(),
        Some(json!({"number":3}))
    );
    assert_eq!(
        destination("git@github.com:Owner/Project.git"),
        Some("Owner/Project")
    );
    assert_eq!(
        destination("https://github.com/Owner/Project"),
        Some("Owner/Project")
    );
    for url in [
        "https://user@github.com/a/b",
        "https://github.com/a/b?token=x",
        "https://github.com.evil/a/b",
        "file:///a/b",
        "https://github.com/a/../b",
        "https://github.com/a/b.GIT",
        "https://github.com/a/b.git.git",
    ] {
        assert!(destination(url).is_none());
    }
    let mut body = json!({"kind":"pull_request","operation_id":Uuid::new_v4().to_string(),
        "target":{"project_id":"p","task_id":"t","attempt_id":"a","snapshot_id":"s","candidate_hash":"a".repeat(64)},
        "preview":"b".repeat(64),"action":"create","title":"Title","body":"Body","method":null,"prior":null,"feedback":null});
    assert!(valid_command(&body));
    assert!(valid_text("Review 👩‍💻", "First\r\nSecond", None));
    for mark in ['\u{061c}', '\u{200e}', '\u{200f}', '\u{202e}', '\u{2069}'] {
        assert!(!valid_text(&format!("Review{mark}"), "", None));
        assert!(!valid_text("Review", &mark.to_string(), None));
    }
    body["action"] = json!("apply");
    assert!(!valid_command(&body));
    body["action"] = json!("update");
    body["target"]["index"] = Value::Null;
    assert!(!valid_command(&body));
    body["target"].as_object_mut().unwrap().remove("index");
    body.as_object_mut().unwrap().remove("prior");
    assert!(!valid_command(&body));
}

fn simulated(_: &Path, endpoint: &str, input: Option<&Value>) -> Result<Value> {
    match endpoint {
        "user" => Ok(json!({"login":"owner","id":9})),
        "repos/owner/project" => Ok(
            json!({"id":7,"node_id":"repo7","full_name":"owner/project","visibility":"private",
            "permissions":{"push":true},"archived":false,"disabled":false,"allow_merge_commit":true}),
        ),
        "graphql" => {
            let request = input.unwrap();
            assert!(request["query"]
                .as_str()
                .unwrap()
                .starts_with("mutation Create"));
            let data = &request["variables"]["input"];
            assert_eq!(data["baseRefName"], "main");
            let mut response = created(&data["headRefName"]);
            if data["title"] == "Refused" || data["title"] == "Partial" {
                response["errors"] = json!([{"type":"FORBIDDEN"}]);
                if data["title"] == "Refused" {
                    response["data"]["createPullRequest"] = Value::Null;
                }
            }
            Ok(response)
        }
        name if name
            .starts_with("repos/owner/project/pulls?state=all&head=owner%3Aagentpane%2Ftask-") =>
        {
            Ok(json!([]))
        }
        _ => bail!("Unexpected GitHub operation."),
    }
}

fn created(branch: &Value) -> Value {
    json!({"data":{"createPullRequest":{"pullRequest":{"id":"pr11","fullDatabaseId":PR_ID.to_string(),"number":3,
        "repository":{"id":"repo7"},"baseRefName":"main","headRefName":branch}}}})
}

fn policy_sample() -> Value {
    json!({"isDraft":false,"isInMergeQueue":false,"isMergeQueueEnabled":false,"viewerCanMergeAsAdmin":false,
        "baseRef":{"branchProtectionRule":null},"mergeStateStatus":"CLEAN","reviewDecision":null,"reviewRequests":{"totalCount":0},
        "latestReviews":{"nodes":[],"pageInfo":{"hasNextPage":false}},
        "reviewThreads":{"nodes":[],"pageInfo":{"hasNextPage":false}},
        "commits":{"nodes":[{"commit":{"statusCheckRollup":null}}]}})
}

#[test]
fn publication_merge_policy_requires_complete_current_evidence() -> Result<()> {
    let mut rollup = json!({"state":"SUCCESS","contexts":{"totalCount":1,"pageInfo":{"hasNextPage":false},
        "nodes":[{"__typename":"CheckRun","id":"one","status":"COMPLETED","conclusion":"SUCCESS"}]}});
    assert!(merge::green(&rollup));
    rollup["contexts"]["totalCount"] = json!(2);
    assert!(!merge::green(&rollup));
    rollup["contexts"]["totalCount"] = json!(1);
    rollup["contexts"]["nodes"][0]["status"] = Value::Null;
    assert!(!merge::green(&rollup));
    let mut p = policy_sample();
    assert!(merge::evaluate(&p)?.hold.is_none());
    p["baseRef"]["branchProtectionRule"] = json!({"requiresApprovingReviews":true,"requiredApprovingReviewCount":1,
        "requiresStatusChecks":false,"requiresLinearHistory":false});
    assert!(merge::evaluate(&p)?.hold.is_some());
    p["reviewDecision"] = json!("APPROVED");
    assert!(merge::evaluate(&p)?.hold.is_none());
    p["commits"]["nodes"][0]["commit"]["statusCheckRollup"] = json!({"state":"PENDING"});
    assert!(merge::evaluate(&p)?.hold.is_some());
    p["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["state"] = json!("SUCCESS");
    assert!(merge::evaluate(&p)?.hold.is_none());
    for (key, value) in [
        ("reviewDecision", json!("REVIEW_REQUIRED")),
        ("reviewDecision", json!("CHANGES_REQUESTED")),
        ("isMergeQueueEnabled", json!(true)),
        ("isInMergeQueue", json!(true)),
        ("mergeStateStatus", json!("BLOCKED")),
        ("isDraft", Value::Null),
    ] {
        let mut blocked = p.clone();
        blocked[key] = value;
        assert!(merge::evaluate(&blocked)?.hold.is_some());
        if key == "isInMergeQueue" {
            assert!(!merge::evaluate(&blocked)?.can_rework);
        }
    }
    Ok(())
}

fn fixture_merge(bare: &Path, base: &str, head: &str, squash: bool) -> Result<String> {
    let run = |root: &Path, args: &[&str]| -> Result<String> {
        let bytes = super::git::output(
            workspace::workspace_git_command(root)?
                .env("GIT_ASKPASS", "")
                .args(["-c", "commit.gpgsign=false"])
                .args(args),
            bare,
            &[],
            64 * 1024,
        )?;
        Ok(String::from_utf8(bytes)?.trim().to_owned())
    };
    let tree = if squash {
        let worktree = bare.with_file_name(format!("squash-{}", Uuid::new_v4()));
        let path = worktree
            .to_str()
            .context("Invalid fixture worktree path.")?;
        run(bare, &["worktree", "add", "--detach", "-q", path, base])?;
        let merged = run(
            &worktree,
            &["merge", "--squash", "--no-commit", "--no-edit", head],
        )
        .and_then(|_| run(&worktree, &["write-tree"]));
        run(bare, &["worktree", "remove", "--force", path])?;
        merged?
    } else {
        format!("{head}^{{tree}}")
    };
    let subject = "Merge reviewed changes";
    valid_message(subject)?;
    let mut args = vec!["commit-tree", &tree, "-p", base];
    if !squash {
        args.extend(["-p", head]);
    }
    args.extend(["-m", subject]);
    let result = run(bare, &args)?;
    assert_eq!(run(bare, &["log", "-1", "--format=%B", &result])?, subject);
    run(bare, &["update-ref", "refs/heads/main", &result, base])?;
    Ok(result)
}

pub(super) fn fixture_api(bare: &Path, endpoint: &str, input: Option<&Value>) -> Result<Value> {
    let branch = workspace::branch::task_name("task");
    let saved = bare.join("fixture-pr.json");
    let squash = bare.join("allow-squash").try_exists()?;
    let repo = json!({"id":7,"full_name":"Owner/Project"});
    let search = format!(
        "repos/Owner/Project/pulls?state=all&head=Owner%3A{}&per_page=2",
        branch.replace('/', "%2F")
    );
    match (endpoint, input) {
        ("user", None) => Ok(json!({"login":"owner","id":9})),
        ("repos/Owner/Project", None) => Ok(
            json!({"id":7,"node_id":"repo7","full_name":"Owner/Project","visibility":"private",
            "permissions":{"push":true},"archived":false,"disabled":false,
            "allow_merge_commit":true,"allow_squash_merge":squash}),
        ),
        ("graphql", Some(query)) if query["query"] == merge::CONSTRAINED => {
            let base = git(bare, &["rev-parse", "refs/heads/main"]);
            let head = git(
                bare,
                &[
                    "for-each-ref",
                    "--format=%(objectname)",
                    &format!("refs/heads/{branch}"),
                ],
            );
            let mut node = json!({"id":"repo7","databaseId":7,"nameWithOwner":"Owner/Project","visibility":"PRIVATE",
                "isArchived":false,"isDisabled":false,"isFork":false,"mergeCommitAllowed":true,"viewerPermission":"WRITE",
                "base":{"name":"main","prefix":"refs/heads/","target":{"oid":base}},"head":null});
            if !head.is_empty() {
                node["head"] = json!({"name":branch,"prefix":"refs/heads/","target":{"oid":head}});
            }
            if saved.exists() {
                let mut pr: Value = serde_json::from_slice(&fs::read(&saved)?)?;
                pr.as_object_mut().unwrap().extend(json!({"id":"pr11","fullDatabaseId":PR_ID.to_string(),
                    "state":"OPEN","merged":false,"isDraft":false,"isCrossRepository":false,
                    "headRefName":branch,"baseRefName":"main","baseRefOid":base,"headRefOid":head,
                    "headRepository":{"id":"repo7"},"baseRepository":{"id":"repo7"},"autoMergeRequest":null,
                    "mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","reviewDecision":"APPROVED",
                    "isInMergeQueue":false,"isMergeQueueEnabled":false,
                    "commits":{"nodes":[{"commit":{"oid":head,"statusCheckRollup":{"state":"SUCCESS",
                        "contexts":{"totalCount":1,"pageInfo":{"hasNextPage":false},
                            "nodes":[{"__typename":"StatusContext","id":"unit","state":"SUCCESS"}]}}}}]}})
                    .as_object().unwrap().clone());
                node["pullRequest"] = pr;
            }
            Ok(json!({"data":{"node":node,"viewer":{"login":"owner","databaseId":9}}}))
        }
        ("graphql", Some(query))
            if query["query"] == merge::POLICY || query["query"] == merge::MERGE =>
        {
            let mut pr: Value = serde_json::from_slice(&fs::read(&saved)?)?;
            assert_eq!(pr["state"], "open");
            let head = git(bare, &["rev-parse", &format!("refs/heads/{branch}")]);
            let base = git(bare, &["rev-parse", "refs/heads/main"]);
            let mut node = policy_sample();
            node["title"] = pr["title"].clone();
            node["body"] = json!(pr["body"].as_str().unwrap_or(""));
            node.as_object_mut().unwrap().extend(json!({"id":"pr11","fullDatabaseId":PR_ID.to_string(),"number":3,"state":"OPEN",
                "headRefName":branch,"headRefOid":head,"baseRefName":"main",
                "repository":{"id":"repo7","nameWithOwner":"Owner/Project","visibility":"PRIVATE",
                    "mergeCommitAllowed":true,"squashMergeAllowed":squash,"rebaseMergeAllowed":false},
                "headRepository":{"id":"repo7"}}).as_object().unwrap().clone());
            node["baseRef"]["name"] = json!("main");
            node["baseRef"]["prefix"] = json!("refs/heads/");
            node["baseRef"]["target"] = json!({"oid":base});
            node["commits"]["nodes"][0]["commit"]["oid"] = json!(head);
            if query["query"] == merge::POLICY {
                assert_eq!(query["variables"], json!({"id":"pr11"}));
                return Ok(json!({"data":{"node":node,"viewer":{"login":"owner","databaseId":9}}}));
            }
            let method = if squash { "SQUASH" } else { "MERGE" };
            assert_eq!(
                query["variables"],
                json!({"input":{"pullRequestId":"pr11","expectedHeadOid":head,"mergeMethod":method}})
            );
            if bare.join("refuse-merge").exists() {
                pr["title"] = json!("Changed during the refusal");
                fs::write(saved, serde_json::to_vec(&pr)?)?;
                return Ok(json!({"data":null,"errors":[{"type":"FORBIDDEN"}]}));
            }
            let result = fixture_merge(bare, &base, &head, squash)?;
            pr["head"]["sha"] = json!(head);
            pr["state"] = json!("closed");
            pr["merged_at"] = json!("2026-12-24T00:00:00Z");
            pr["merge_commit_sha"] = json!(result);
            fs::write(saved, serde_json::to_vec(&pr)?)?;
            ensure!(!bare.join("lose-merge-reply").exists(), "Lost merge reply.");
            node["state"] = json!("MERGED");
            node["mergeCommit"] = json!({"oid":result});
            Ok(json!({"data":{"mergePullRequest":{"pullRequest":node}}}))
        }
        ("graphql", Some(query))
            if query["query"]
                .as_str()
                .unwrap()
                .starts_with("mutation Create") =>
        {
            let data = &query["variables"]["input"];
            let (title, body) = if data["title"] == "Task changes" {
                ("Task changes", "")
            } else {
                ("Reviewed change", "Ready for review")
            };
            assert_eq!(
                data,
                &json!({"repositoryId":"repo7","headRefName":branch,"baseRefName":"main","title":title,"body":body,"maintainerCanModify":false})
            );
            assert!(!saved.exists());
            let head = git(bare, &["rev-parse", &format!("refs/heads/{branch}")]);
            let base = git(bare, &["rev-parse", "refs/heads/main"]);
            let pr = json!({"created_head":head,"number":3,"id":PR_ID,"node_id":"pr11","merged_at":null,"title":data["title"],"body":data["body"],"state":"open",
                "head":{"ref":branch,"sha":head,"repo":repo},"base":{"ref":"main","sha":base,"repo":repo},
                "user":{"login":"owner","id":9},"html_url":"https://github.com/Owner/Project/pull/3"});
            fs::write(saved, serde_json::to_vec(&pr)?)?;
            ensure!(
                !bare.join("lose-create-reply").exists(),
                "Lost creation reply."
            );
            Ok(created(&data["headRefName"]))
        }
        (name, None) if name == search => {
            if !saved.exists() {
                return Ok(json!([]));
            }
            let mut pr: Value = serde_json::from_slice(&fs::read(saved)?)?;
            let created = pr.as_object_mut().unwrap().remove("created_head").unwrap();
            // Follow branch updates while preserving deliberately mismatched PR observations.
            if pr["state"] == "open" && pr["head"]["sha"] == created {
                let head = git(
                    bare,
                    &[
                        "for-each-ref",
                        "--format=%(objectname)",
                        &format!("refs/heads/{branch}"),
                    ],
                );
                if !head.is_empty() {
                    pr["head"]["sha"] = json!(head);
                }
            }
            Ok(json!([pr]))
        }
        _ => panic!("Unexpected simulated GitHub call"),
    }
}

#[test]
fn publication_requires_remote_base_exact_leases_and_independent_pr_confirmation() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("publication-{}", Uuid::new_v4()));
    journal::directory(&dir)?;
    let dir = dir.canonicalize()?;
    let cleanup = Scratch(dir.clone());
    let source = dir.join("source");
    let bare = dir.join("remote");
    fs::create_dir(&source)?;
    git(&source, &["init", "-q", "-b", "main"]);
    let commit = |text: &str| -> Result<String> {
        let subject = "Record task changes for review";
        valid_message(subject)?;
        fs::write(source.join("file"), text)?;
        git(&source, &["add", "file"]);
        git(
            &source,
            &["-c", "commit.gpgsign=false", "commit", "-qm", subject],
        );
        assert_eq!(git(&source, &["log", "-1", "--format=%B"]), subject);
        workspace::head(&source)
    };
    let base = commit("base")?;
    let mut clone = workspace::workspace_git_command(&dir)?;
    ensure!(
        clone
            .env("GIT_ALLOW_PROTOCOL", "file")
            .args(["clone", "--bare", "--local", "-q"])
            .arg(&source)
            .arg(&bare)
            .status()?
            .success(),
        "Cannot prepare the disposable remote."
    );
    let first = commit("first")?;
    let repo = workspace::inspect_for_registration(&source)?;
    {
        use crate::snapshot::comparison::delivery::repository_lock;
        let held = repository_lock(&repo.common_directory)?;
        assert!(repository_lock(&repo.common_directory.join(".")).is_err());
        let _independent = repository_lock(&bare)?;
        drop(held);
        let _reacquired = repository_lock(&repo.common_directory)?;
    }
    let root = dir.join("private");
    journal::directory(&root)?;
    journal::directory(&dir.join("home"))?;
    let client = Transport {
        git: git::Git::inspect(&repo, &dir, None)?,
        root,
        repository: "owner/project".into(),
        gh: dir.join("fake-gh"),
        config: dir.join("account $dir").join(".config/gh"),
        pin: String::new(),
        bare: Some(bare),
        simulated: Some(simulated),
        _scratch: cleanup,
    };
    let account = dir.join("account $dir");
    for helper in [false, true] {
        let mut cmd = client.git.private(&client.root, &client.gh);
        client.account(&mut cmd, helper)?;
        let env = |key: &str| {
            cmd.get_envs()
                .find(|(k, _)| *k == key)
                .and_then(|(_, v)| v)
                .map(PathBuf::from)
        };
        if helper {
            assert_eq!(env("HOME"), Some(dir.join("home")));
            assert_eq!(env("GH_CONFIG_DIR"), None);
            assert_eq!(env("AGENTPANE_GH_HOME").as_ref(), Some(&account));
            assert_eq!(env("AGENTPANE_GH_CONFIG").as_ref(), Some(&client.config));
            assert_eq!(env("AGENTPANE_GH_BIN").as_ref(), Some(&client.gh));
            assert!(cmd
                .get_args()
                .all(|arg| !arg.to_string_lossy().contains(dir.to_str().unwrap())));
        } else {
            assert_eq!(env("HOME").as_ref(), Some(&account));
            assert_eq!(env("GH_CONFIG_DIR").as_ref(), Some(&client.config));
        }
    }
    client.git.run(
        &client.root,
        &["init", "-q", "--template=", "--initial-branch=publication"],
    )?;
    let branch = workspace::branch::task_name("task");
    let initial = client.observe("main", &branch)?;
    for timeout in [Duration::ZERO, Duration::from_secs(300)] {
        let mut launch = git::Launch::default();
        let allowed = std::cell::Cell::new(true);
        let result = git::capture_while(
            client.git.private_git(&client.root)?.arg("--version"),
            &client.root,
            &[],
            4096,
            timeout,
            || allowed.replace(false),
            &mut launch,
        );
        assert!(launch.started && result.is_err());
    }
    for permitted in [false, true] {
        let gate = |spawn: &mut dyn FnMut() -> Result<()>| {
            ensure!(permitted, "Revoked.");
            spawn()
        };
        let guard = git::Gate {
            handoff: &gate,
            running: &|| true,
        };
        let mut launch = git::Launch {
            gate: Some(&guard),
            started: false,
        };
        let result = git::capture_while(
            std::process::Command::new("/bin/cat").arg("-"),
            &client.root,
            b"staged",
            4096,
            Duration::from_secs(5),
            || true,
            &mut launch,
        );
        assert_eq!(launch.started, permitted);
        if permitted {
            assert_eq!(result?, (true, b"staged".to_vec()));
        } else {
            assert_eq!(result.unwrap_err().to_string(), "Revoked.");
        }
    }
    assert!(client.fetch("main", &base, &first, || true).is_err());
    assert_eq!(client.refs("main", &branch)?.1, None);
    client.fetch("main", &base, &base, || true)?;
    client.import(&repo, &base, &first)?;
    assert_eq!(pull::decision(None, &initial, &first).2, Some("create"));
    let mut record = Record {
        selected_input: None,
        instance: String::new(),
        sequence: 0,
        id: Uuid::new_v4().to_string(),
        prior: None,
        target: Request {
            project_id: Some("p".into()),
            task_id: "task".into(),
            attempt_id: "a".into(),
            snapshot_id: "s".into(),
            candidate_hash: "a".repeat(64),
            index: None,
        },
        request: String::new(),
        action: "create".into(),
        preview: "b".repeat(64),
        registration: "project".into(),
        generation: Uuid::new_v4().to_string(),
        repository: client.repository.clone(),
        repository_identity: Some(repo.identity.clone()),
        repo_id: 7,
        repo_node: "repo7".into(),
        pr_node: None,
        method: None,
        integration: None,
        combined: None,
        branch: branch.clone(),
        target_branch: "main".into(),
        base: base.clone(),
        target_head: base.clone(),
        head: first.clone(),
        actor: "owner".into(),
        actor_id: 9,
        visibility: "private".into(),
        text_hash: json_hash(&("Title", "Body"))?,
        published: None,
        unpublished_target: None,
        recovered_create: None,
        hook_session: None,
        number: None,
        pr_id: None,
        state: "pushing".into(),
        reason: String::new(),
        progress: vec![],
    };
    let paths = InstancePaths::resolve(Some(dir.join("instance")))?;
    fs::create_dir_all(&paths.state)?;
    fs::create_dir_all(&paths.artifacts)?;
    let app = Application::new(
        paths.clone(),
        Store::open(&paths.database)?,
        std::env::current_exe()?,
    )?;
    let legacy = serde_json::to_string(&record)?;
    assert!(!legacy.contains("\"combined\""));
    assert_eq!(
        serde_json::to_string(&serde_json::from_str::<Record>(&legacy)?)?,
        legacy
    );
    let mut create = Command {
        allow_input: None,
        kind: "pull_request".into(),
        operation_id: record.id.clone(),
        target: record.target.clone(),
        action: "create".into(),
        preview: record.preview.clone(),
        title: "Title".into(),
        body: "Body".into(),
        method: Some("merge".into()),
        prior: None,
        feedback: None,
    };
    let path = "/api/delivery/command";
    let mut body = serde_json::to_value(&create)?;
    assert!(request(&app, path, body.clone()).is_err());
    assert_eq!(client.refs("main", &branch)?.1, None);
    record.request = json_hash(&create)?;
    {
        let _busy = acquire(&paths.artifacts)?;
        let stopped = std::sync::Arc::new(AtomicBool::new(false));
        let mut cancel = body.clone();
        cancel["action"] = json!("cancel");
        cancel["prior"] = json!(record.id);
        cancel["operation_id"] = json!(Uuid::new_v4().to_string());
        let view = json!({"target":record.target,"operation_id":record.id,"actions":["cancel"],
            "preview":record.preview,"state":"pushing","method":"merge","title":"Title","body":"Body"});
        *app.delivery_runner.lock().unwrap() = Some(Active {
            target: record.target.clone(),
            cancelled: stopped.clone(),
            view: view.clone(),
        });
        let query =
            json!({"target":record.target,"title":null,"body":null,"method":null,"live":false});
        assert_eq!(request(&app, "/api/delivery/preview", query)?, view);
        assert_eq!(request(&app, path, cancel)?["result"]["state"], "recorded");
        assert!(stopped.load(std::sync::atomic::Ordering::Acquire));
        assert!(matches!(
            client.push(
                &branch,
                &first,
                None,
                || !stopped.load(std::sync::atomic::Ordering::Acquire),
                None
            )?,
            transport::Push::NotSent
        ));
        assert_eq!(client.refs("main", &branch)?.1, None);
        *app.delivery_runner.lock().unwrap() = None;
    }
    record.state = "interrupted".into();
    assert_eq!(
        pull::decision(Some(&record), &initial, &first).2,
        Some("refresh")
    );
    let mut interrupted = record.clone();
    let boot = crate::supervisor::system_boot_identity()?;
    interrupted.hook_session = Some((boot.clone(), None));
    assert!(interrupted.require_stopped_hook().is_err());
    let (platform, _) = boot.rsplit_once(':').context("Missing boot identity")?;
    interrupted.hook_session = Some((format!("{platform}:{}", Uuid::new_v4()), None));
    interrupted.save(&app, "interrupted", "Pre-push hook outcome unconfirmed.")?;
    reconcile::startup(&app.store, &paths)?;
    assert!(reconcile::cleanup_binding(&*app.store.lock()?, &paths, "task").is_err());

    let mut refresh = record.clone();
    let mut command: Command = serde_json::from_value(body.clone())?;
    command.operation_id = Uuid::new_v4().to_string();
    command.action = "refresh".into();
    command.prior = Some(interrupted.id.clone());
    refresh.id = command.operation_id.clone();
    refresh.action = command.action.clone();
    refresh.prior = command.prior.clone();
    refresh.sequence = 1;
    refresh.request = json_hash(&command)?;
    refresh.state = "failed".into();
    assert!(!refresh.recovers_create(&interrupted)?);
    let observed = client.observe("main", &branch)?;
    refresh.confirm_stopped_create(&interrupted, &observed)?;
    refresh.save(&app, "failed", "Interrupted pre-push check cleared.")?;
    app.store.lock()?.execute(
        "DELETE FROM operation_receipts WHERE operation_id=?1",
        [&refresh.id],
    )?;
    assert!(reconcile::cleanup_binding(&*app.store.lock()?, &paths, "task").is_err());
    reconcile::startup(&app.store, &paths)?;
    assert!(!reconcile::cleanup_binding(&*app.store.lock()?, &paths, "task")?.1);
    let mut different = interrupted.clone();
    different.hook_session = Some((boot, None));
    assert!(!refresh.recovers_create(&different)?);

    create.operation_id = Uuid::new_v4().to_string();
    create.prior = Some(refresh.id.clone());
    body = serde_json::to_value(&create)?;
    record.id = create.operation_id.clone();
    record.prior = create.prior.clone();
    record.sequence = 2;
    record.request = json_hash(&create)?;
    record.state = "failed".into();
    assert!(!record.proven_unpublished());
    assert_eq!(
        pull::decision(Some(&record), &initial, &first).2,
        Some("create")
    );
    record.failed_push(&app, &initial, "Push did not start.")?;
    assert!(!reconcile::cleanup_history(&*app.store.lock()?, &paths, "task")?.1);
    record.save(&app, "pushing", "Push outcome unconfirmed.")?;
    assert!(reconcile::cleanup_history(&*app.store.lock()?, &paths, "task").is_err());
    let folder = paths.root.join("pull-requests");
    for bytes in [b"{".to_vec(), serde_json::to_vec(&record)?] {
        let tmp = folder.join(format!(".{}.{}.tmp", record.id, Uuid::new_v4()));
        crate::config::atomic_write_mode(&tmp, &bytes, Some(0o600))?;
        reconcile::startup(&app.store, &paths)?;
        assert_eq!(journal::entries(&paths)?.len(), 3);
    }
    assert!(matches!(
        client.push(&branch, &first, None, || true, None)?,
        transport::Push::Sent
    ));
    app.store.lock()?.execute(
        "DELETE FROM operation_receipts WHERE operation_id=?1",
        [&record.id],
    )?;
    reconcile::startup(&app.store, &paths)?;
    assert!(reconcile::require_settled(&paths).is_err());
    let restored = reconcile::history(&app.store, &paths)?;
    assert_eq!(restored.len(), 3);
    {
        let db = app.store.lock()?;
        assert!(journal::require_available(&db, &repo.identity, "other").is_err());
        journal::require_available(&db, "git:/independent", "other")?;
    }
    let reply = request(&app, path, body.clone())?;
    assert_eq!(
        reply,
        json!({"result":{"operation_id":record.id,"entity_kind":"pull_request","entity_id":"task",
        "state":"recorded","version":null,"detail":{"target":record.target,"action":"create","preview":record.preview}}})
    );
    body["title"] = json!("Changed");
    assert!(request(&app, path, body).is_err());
    let bare = client.bare.as_deref().unwrap();
    let subject = "Advance the publication target";
    valid_message(subject)?;
    let advanced = git(
        bare,
        &[
            "commit-tree",
            &format!("{base}^{{tree}}"),
            "-p",
            &base,
            "-m",
            subject,
        ],
    );
    assert_eq!(git(bare, &["log", "-1", "--format=%B", &advanced]), subject);
    git(bare, &["update-ref", "refs/heads/main", &advanced, &base]);
    let mut pushed = client.observe("main", &branch)?;
    assert_eq!(pushed.target, advanced);
    let mut advanced_before_push = initial.clone();
    advanced_before_push.target.clone_from(&advanced);
    refresh.target_head.clone_from(&advanced);
    refresh.confirm_stopped_create(&interrupted, &advanced_before_push)?;
    assert!(!refresh.recovers_create(&interrupted)?);
    assert_eq!(
        pull::decision(Some(&interrupted), &advanced_before_push, &first).2,
        Some("refresh")
    );
    assert_eq!(
        pull::decision(Some(&record), &advanced_before_push, &first).2,
        None
    );
    assert_eq!(interrupted.target_head, base);
    assert_eq!(pull::decision(Some(&interrupted), &pushed, &first).2, None);
    client.fetch("main", &advanced, &base, || true)?;
    assert_eq!(pushed.head.as_ref(), Some(&first));
    assert_eq!(pull::decision(None, &pushed, &first).2, None);
    assert_eq!(
        pull::decision(restored.last(), &pushed, &first).2,
        Some("refresh")
    );
    record.published = Some(first.clone());
    record.save(&app, "pushed", "Confirmed task branch.")?;
    journal::require_available(&*app.store.lock()?, &repo.identity, "other")?;
    reconcile::require_settled(&paths)?;
    assert_eq!(
        pull::decision(Some(&record), &pushed, &first).2,
        Some("open")
    );
    record.save(&app, "creating", "Pull request outcome unconfirmed.")?;
    assert!(client
        .open("repo7", &branch, "main", "Partial", "Body", None)
        .is_err());
    assert_eq!(pull::decision(Some(&record), &pushed, &first).2, None);
    assert!(matches!(
        client.open("repo7", &branch, "main", "Refused", "Body", None)?,
        github::Mutation::Refused
    ));
    record.save(&app, "pushed", "GitHub refused creation.")?;
    assert_eq!(
        pull::decision(Some(&record), &pushed, &first).2,
        Some("open")
    );
    record.save(&app, "creating", "Pull request outcome unconfirmed.")?;
    let github::Mutation::Reply((id, number, node)) =
        client.open("repo7", &branch, "main", "Title", "Body", None)?
    else {
        bail!("Expected PR.")
    };
    assert_eq!(id, PR_ID);
    assert_eq!(pull::decision(Some(&record), &pushed, &first).2, None);
    pushed.pr = Some(github::Pull {
        node: node.clone(),
        merged: None,
        id,
        number,
        open: true,
        head: first.clone(),
        title: "Title".into(),
        body: "Body".into(),
    });
    assert_eq!(
        pull::decision(Some(&record), &pushed, &first).2,
        Some("refresh")
    );
    record.number = Some(number);
    record.pr_id = Some(id);
    record.pr_node = Some(node);
    record.save(&app, "open", "Confirmed pull request.")?;
    let mut closed = pushed.clone();
    closed.pr.as_mut().unwrap().open = false;
    assert!(!pull::confirmed_closed(&record, &pushed));
    assert!(pull::confirmed_closed(&record, &closed));
    closed.head = None;
    assert!(pull::confirmed_closed(&record, &closed));
    let sibling = workspace::branch::task_name("sibling");
    pull::require_destination(
        std::slice::from_ref(&record),
        "sibling",
        &pushed,
        &sibling,
        "main",
    )?;
    for pending in ["merging", "queued"] {
        record.state = pending.into();
        let history = std::slice::from_ref(&record);
        assert!(pull::require_destination(history, "sibling", &pushed, &sibling, "main").is_err());
        pull::require_destination(history, "sibling", &pushed, &sibling, "release")?;
        assert!(
            pull::require_destination(history, "sibling", &pushed, &branch, "release").is_err()
        );
        assert_eq!(pull::decision(Some(&record), &pushed, &first).2, None);
    }
    record.state = "failed".into();
    assert_eq!(pull::decision(Some(&record), &pushed, &first).0, "open");
    let second = commit("second")?;
    client.import(&repo, &first, &second)?;
    assert_eq!(client.refs("main", &branch)?.1.as_ref(), Some(&first));
    for stale in [None, Some(base.as_str())] {
        assert!(matches!(
            client.push(&branch, &second, stale, || true, None)?,
            transport::Push::Rejected
        ));
        assert_eq!(client.refs("main", &branch)?.1.as_ref(), Some(&first));
    }
    record.state = "rework".into();
    let mut prior = record.clone();
    prior.action = "rework".into();
    let destination = |remote: &github::Remote| {
        pull::require_destination(
            std::slice::from_ref(&prior),
            "task",
            remote,
            &branch,
            "main",
        )
    };
    destination(&pushed)?;
    let mut foreign = pushed.clone();
    foreign.head = Some(second.clone());
    assert!(destination(&foreign).is_err());
    foreign.head = None;
    assert!(destination(&foreign).is_err());
    foreign = pushed.clone();
    foreign.pr.as_mut().unwrap().body.push_str(" changed");
    assert!(destination(&foreign).is_err());
    foreign = pushed.clone();
    foreign.pr.as_mut().unwrap().id += 1;
    assert!(destination(&foreign).is_err());
    foreign.pr = None;
    assert!(destination(&foreign).is_err());
    pushed.pr.as_mut().unwrap().node = "foreign".into();
    assert!(destination(&pushed).is_err());
    assert_eq!(pull::decision(Some(&record), &pushed, &second).2, None);
    pushed.pr.as_mut().unwrap().node = "pr11".into();
    assert_eq!(
        pull::decision(Some(&record), &pushed, &second).2,
        Some("update")
    );
    pushed.pr.as_mut().unwrap().open = false;
    assert!(destination(&pushed).is_err());
    assert_eq!(pull::decision(Some(&record), &pushed, &second).2, None);
    pushed.pr.as_mut().unwrap().open = true;
    record.prior = Some(record.id.clone());
    record.id = Uuid::new_v4().to_string();
    record.sequence += 1;
    record.action = "update".into();
    record.state = "interrupted".into();
    record.head = second.clone();
    assert_ne!(record.target_head, pushed.target);
    assert_eq!(
        pull::decision(Some(&record), &pushed, &second).2,
        Some("refresh")
    );
    pushed.pr.as_mut().unwrap().body = "Changed".into();
    assert_eq!(pull::decision(Some(&record), &pushed, &second).2, None);
    pushed.pr.as_mut().unwrap().body = "Body".into();
    pushed.pr.as_mut().unwrap().node = "foreign".into();
    assert_eq!(pull::decision(Some(&record), &pushed, &second).2, None);
    pushed.pr.as_mut().unwrap().node = "pr11".into();
    record.target_head = advanced;
    record.state = "failed".into();
    assert_eq!(
        pull::decision(Some(&record), &pushed, &second).2,
        Some("update")
    );
    record.save(&app, "updating", "Update outcome unconfirmed.")?;
    for tip in [None, Some(first.clone())] {
        closed.head = tip;
        assert_eq!(pull::decision(Some(&record), &closed, &second).2, None);
        assert!(!pull::confirmed_closed(&record, &closed));
    }
    assert!(reconcile::require_settled(&paths).is_err());
    assert_eq!(pull::decision(Some(&record), &pushed, &second).2, None);
    assert!(matches!(
        client.push(&branch, &second, Some(&first), || true, None)?,
        transport::Push::Sent
    ));
    assert_eq!(client.refs("main", &branch)?.1, Some(second.clone()));
    assert!(matches!(
        client.push(&branch, &first, Some(&second), || true, None)?,
        transport::Push::NotSent
    ));
    assert_eq!(client.refs("main", &branch)?.1.as_ref(), Some(&second));
    pushed.head = Some(second.clone());
    pushed.pr.as_mut().unwrap().head = second.clone();
    closed.head = Some(second.clone());
    assert!(!pull::confirmed_closed(&record, &closed));
    closed.pr.as_mut().unwrap().head = second.clone();
    assert!(pull::confirmed_closed(&record, &closed));
    closed.head = None;
    assert!(!pull::confirmed_closed(&record, &closed));
    assert_eq!(
        pull::decision(Some(&record), &pushed, &second).2,
        Some("refresh")
    );
    pushed.target = base.clone();
    assert_eq!(
        pull::decision(Some(&record), &pushed, &second).2,
        Some("refresh")
    );
    pushed.head = Some(first.clone());
    assert_eq!(pull::decision(Some(&record), &pushed, &second).2, None);
    pushed.head = Some(second.clone());
    assert_eq!(reconcile::history(&app.store, &paths)?.len(), 4);
    record.published = Some(second.clone());
    record.save(&app, "open", "Confirmed the updated pull request.")?;
    reconcile::require_settled(&paths)?;
    record.prior = Some(record.id.clone());
    record.id = Uuid::new_v4().to_string();
    record.sequence += 1;
    record.action = "rework".into();
    record.progress.clear();
    record.persist(&paths, "interrupted", "Checking the local changes request.")?;
    reconcile::startup(&app.store, &paths)?;
    let recovered = reconcile::history(&app.store, &paths)?.pop().unwrap();
    assert_eq!(recovered.id, record.id);
    assert_eq!(recovered.state, "failed");
    assert_eq!(pull::decision(Some(&recovered), &pushed, &second).0, "open");
    reconcile::require_settled(&paths)?;
    let rounds = [
        (base.as_str(), first.as_str()),
        (first.as_str(), second.as_str()),
    ];
    let rewrite = |rev: &str, parent: &str| -> Result<String> {
        let subject = "Integrate reviewed changes";
        valid_message(subject)?;
        let id = git(
            &source,
            &[
                "commit-tree",
                &format!("{rev}^{{tree}}"),
                "-p",
                parent,
                "-m",
                subject,
            ],
        );
        assert_eq!(git(&source, &["log", "-1", "--format=%B", &id]), subject);
        Ok(id)
    };
    let squash = rewrite(&second, &base)?;
    let one = rewrite(&first, &base)?;
    let rebase = rewrite(&second, &one)?;
    pushed.head = None;
    pushed.pr.as_mut().unwrap().open = false;
    assert!(merge::prove_history(&client, &base, &rounds, &pushed, None).is_err());
    for (method, result) in [("squash", squash), ("rebase", rebase)] {
        client.import(&repo, &base, &result)?;
        pushed.target = result.clone();
        pushed.pr.as_mut().unwrap().merged = Some(result.clone());
        let proof = merge::prove_history(&client, &base, &rounds, &pushed, None)?;
        assert_eq!(proof.method, method);
        assert_eq!(proof.commit, result);
        assert!(
            merge::prove_history(&client, &base, &rounds, &pushed, Some((&first, method))).is_err()
        );
        assert!(
            merge::prove_history(&client, &base, &rounds, &pushed, Some((&base, method))).is_ok()
        );
    }
    pushed.target = one.clone();
    let pr = pushed.pr.as_mut().unwrap();
    pr.head = first.clone();
    pr.merged = Some(one);
    let ambiguous = merge::prove_history(&client, &base, &rounds[..1], &pushed, None)
        .err()
        .unwrap();
    assert!(safe_reason(&ambiguous).contains("squashed or rebased"));
    assert!(merge::prove_history(
        &client,
        &base,
        &rounds[..1],
        &pushed,
        Some((&base, "rebase"))
    )
    .is_ok());

    // Both sides changed "file". The combined blob is neither original blob.
    let parent = rewrite(&second, &base)?;
    let combined = commit("second with first")?;
    let result = rewrite(&combined, &parent)?;
    let tree = git(&source, &["rev-parse", &format!("{result}^{{tree}}")]);
    client.import(&repo, &base, &result)?;
    pushed.target = result.clone();
    pushed.pr.as_mut().unwrap().merged = Some(result);
    let mut pending = recovered;
    pending.prior = Some(pending.id.clone());
    pending.id = Uuid::new_v4().to_string();
    pending.sequence += 1;
    pending.progress.clear();
    pending.action = "merge".into();
    pending.method = Some("squash".into());
    pending.head = first.clone();
    pending.published = Some(first.clone());
    pending.target_head = parent.clone();
    pending.registration = "a".repeat(64);
    let approval = Uuid::new_v4().to_string();
    pending.combined = Some(serde_json::from_value(json!({
        "proposal":Uuid::new_v4().to_string(), "revision":approval, "approval":approval,
        "comparison":"b".repeat(64),
        "point":{
            "source":{
                "task_id":"task","attempt_id":"a","task_version":1,"workspace_id":"workspace",
                "workspace_generation":"a".repeat(64),"branch":branch,"branch_generation":pending.generation,
                "base":base,"head":first,"round_id":"round","snapshot_id":"candidate",
                "candidate_hash":pending.target.candidate_hash,"accepted_snapshot_id":"s",
                "review":null,"cleared":false,"prior_hold":null
            },
            "target":{"registration":pending.registration,"branch":"main","local":parent,
                "remote":{"repository":pending.repository,"target":{"commit":parent},"head":"absent"}},
            "method":"squash","git_hash":"c".repeat(64),"selected_input_hash":null,
            "configuration_hash":"d".repeat(64),"checks":[],"combined_tree":tree
        }
    }))?);
    pending.persist(&paths, "merging", "Awaiting GitHub confirmation.")?;
    reconcile::startup(&app.store, &paths)?;
    let saved = reconcile::history(&app.store, &paths)?.pop().unwrap();
    let approval = saved.combined.as_ref().unwrap();
    let approved_tree = approval.point.combined_tree.as_deref();
    let mut changed = saved.clone();
    changed.target_head.clone_from(&base);
    assert!(!approval.matches(&changed));
    changed.target_head.clone_from(&saved.target_head);
    changed.method = Some("rebase".into());
    assert!(!approval.matches(&changed));
    let prove = |target: &str, method: &str, expected: Option<&str>| {
        merge::prove_result(
            &client,
            &base,
            &rounds[..1],
            &pushed,
            Some((target, method)),
            expected,
        )
    };
    let proof = prove(
        &saved.target_head,
        saved.method.as_deref().unwrap(),
        approved_tree,
    )?;
    assert_eq!(proof.tree, tree);
    assert_eq!(proof.effects.len(), 1);
    assert_eq!(proof.effects[0].path, "file");
    assert!(prove(&base, "squash", approved_tree).is_err());
    assert!(prove(&parent, "merge", approved_tree).is_err());
    assert!(prove(&parent, "squash", Some(&base)).is_err());
    assert!(prove(&parent, "squash", None).is_err());
    Ok(())
}
