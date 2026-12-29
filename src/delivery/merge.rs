use super::*;
use github::Remote;
use transport::Transport;

pub(super) const POLICY:&str = "query Policy($id:ID!){
  viewer{login databaseId}
  node(id:$id){... on PullRequest{
    id fullDatabaseId number state headRefOid headRefName baseRefName title body
    repository{id nameWithOwner visibility mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed} headRepository{id}
    baseRef{name prefix target{oid} branchProtectionRule{requiresApprovingReviews requiredApprovingReviewCount requiresStatusChecks requiresLinearHistory}}
    isDraft isInMergeQueue isMergeQueueEnabled mergeStateStatus reviewDecision viewerCanMergeAsAdmin
    reviewRequests(first:1){totalCount}
    reviewThreads(first:100){pageInfo{hasNextPage} nodes{isResolved}}
    latestReviews(first:100){pageInfo{hasNextPage} nodes{id state author{login}}}
    commits(last:1){nodes{commit{oid statusCheckRollup{state}}}}
  }}
}";
pub(super) const MERGE:&str = "mutation Merge($input:MergePullRequestInput!){mergePullRequest(input:$input){pullRequest{id fullDatabaseId number state headRefOid baseRefName repository{id} isInMergeQueue mergeCommit{oid}}}}";

#[derive(Serialize, PartialEq)]
pub(super) struct Policy {
    pub linear: bool,
    pub can_rework: bool,
    pub digest: String,
    pub check: &'static str,
    pub review: &'static str,
    pub hold: Option<&'static str>,
}

pub(super) fn policy(
    client: &Transport,
    remote: &Remote,
    local: &preview::Local,
) -> Result<Policy> {
    let pr = remote.pr.as_ref().context("Missing linked pull request.")?;
    let data = client
        .graph(POLICY, json!({"id":pr.node}))?
        .context("Check repository access.")?;
    let p = &data["node"];
    ensure!(
        data["viewer"]["login"] == remote.actor
            && data["viewer"]["databaseId"] == remote.actor_id
            && p["id"] == pr.node
            && github::pull_id(&p["fullDatabaseId"])? == pr.id
            && p["number"] == pr.number
            && p["repository"]["id"] == remote.node
            && p["repository"]["nameWithOwner"] == local.repository
            && p["repository"]["visibility"] == remote.visibility.to_ascii_uppercase()
            && [
                ("merge", "mergeCommitAllowed"),
                ("squash", "squashMergeAllowed"),
                ("rebase", "rebaseMergeAllowed")
            ]
            .iter()
            .all(|&(method, key)| p["repository"][key].as_bool()
                == Some(remote.methods.iter().any(|m| m == method)))
            && p["headRepository"]["id"] == remote.node
            && p["state"] == "OPEN"
            && p["title"] == pr.title
            && p["body"] == pr.body
            && p["headRefName"] == local.branch
            && p["baseRefName"] == local.target
            && p["headRefOid"] == pr.head
            && remote.head.as_ref() == Some(&pr.head)
            && p["baseRef"]["prefix"] == "refs/heads/"
            && p["baseRef"]["name"] == local.target
            && p["baseRef"]["target"]["oid"] == remote.target
            && p["commits"]["nodes"][0]["commit"]["oid"] == pr.head,
        "The pull request changed. Refresh before continuing."
    );
    evaluate(p)
}

pub(super) fn evaluate(p: &Value) -> Result<Policy> {
    let (check, passed) = match p["commits"]["nodes"][0]["commit"].get("statusCheckRollup") {
        Some(Value::Null) => ("No GitHub checks reported", true),
        Some(v) if v["state"] == "SUCCESS" => ("GitHub checks passed", true),
        Some(v) if v["state"] == "PENDING" => ("GitHub checks pending", false),
        _ => ("GitHub checks failed or unavailable", false),
    };
    let reviews = &p["latestReviews"];
    let clear = reviews["pageInfo"]["hasNextPage"] == false
        && p["reviewThreads"]["pageInfo"]["hasNextPage"] == false
        && p["reviewThreads"]["nodes"].as_array().is_some_and(|items| {
            items.len() <= 100 && items.iter().all(|t| t["isResolved"] == true)
        })
        && reviews["nodes"].as_array().is_some_and(|items| {
            items.len() <= 100
                && items.iter().all(|r| {
                    matches!(
                        r["state"].as_str(),
                        Some("APPROVED" | "COMMENTED" | "DISMISSED")
                    ) && r["id"].is_string()
                        && r["author"]["login"].is_string()
                })
        })
        && p["reviewRequests"]["totalCount"] == 0;
    let (review, reviewed) = match p.get("reviewDecision") {
        Some(Value::Null) if clear => ("No outstanding GitHub review requirement", true),
        Some(v) if v == "APPROVED" && clear => ("GitHub review approved", true),
        _ => (
            "Resolve outstanding GitHub reviews or requested changes",
            false,
        ),
    };
    let rule = p["baseRef"]
        .get("branchProtectionRule")
        .context("Check target branch protection on GitHub.")?;
    let protection = rule.is_null()
        || (rule["requiresLinearHistory"].is_boolean()
            && (rule["requiresApprovingReviews"] == false
                || (rule["requiresApprovingReviews"] == true
                    && p["reviewDecision"] == "APPROVED"))
            && (rule["requiresStatusChecks"] == false
                || (rule["requiresStatusChecks"] == true
                    && p["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["state"]
                        == "SUCCESS")));
    let hold = if p["isInMergeQueue"] != false || p["isMergeQueueEnabled"] != false {
        Some("Check the merge queue on GitHub. No direct merge is available.")
    } else if p["isDraft"] != false || p["viewerCanMergeAsAdmin"] != false {
        Some("Resolve draft or administrator-only merge conditions on GitHub.")
    } else if !passed {
        Some(check)
    } else if !reviewed {
        Some(review)
    } else if !protection || p["mergeStateStatus"] != "CLEAN" {
        Some("Check conflicts and branch requirements on GitHub.")
    } else {
        None
    };
    Ok(Policy {
        linear: rule["requiresLinearHistory"] == true,
        can_rework: p["isInMergeQueue"] == false,
        digest: json_hash(p)?,
        check,
        review,
        hold,
    })
}

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Integration {
    pub commit: String,
    pub parent: String,
    pub tree: String,
    pub before_tree: String,
    pub method: String,
    pub effects: Vec<Effect>,
}

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Effect {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

impl Integration {
    pub fn valid(&self, r: &journal::Record) -> bool {
        r.number.is_some()
            && r.pr_id.is_some()
            && r.pr_node.is_some()
            && r.published.as_ref() == Some(&r.head)
            && r.method.as_ref() == Some(&self.method)
            && matches!(self.method.as_str(), "merge" | "squash" | "rebase")
            && [&self.parent, &self.commit, &self.tree, &self.before_tree]
                .iter()
                .all(|id| oid(id))
            && self.parent != self.commit
            && self.tree != self.before_tree
            && (1..=256).contains(&self.effects.len())
            && self.effects.iter().all(|e| {
                safe_path(&e.path)
                    && e.before != e.after
                    && e.before.iter().chain(&e.after).all(|v| {
                        v.split_once(" blob ").is_some_and(|(mode, id)| {
                            matches!(mode, "100644" | "100755") && oid(id)
                        })
                    })
            })
    }
}

fn delta(c: &Transport, from: &str, to: &str) -> Result<Vec<u8>> {
    c.git.run(
        &c.root,
        &[
            "diff-tree",
            "--raw",
            "--no-abbrev",
            "--no-commit-id",
            "-r",
            "-z",
            "--no-renames",
            from,
            to,
            "--",
        ],
    )
}

fn parents(c: &Transport, id: &str) -> Result<Vec<String>> {
    ensure!(oid(id), "Invalid commit.");
    let line = String::from_utf8(c.git.run(&c.root, &["log", "-1", "--format=%P", id])?)?;
    let ids: Vec<_> = line.split_whitespace().map(str::to_owned).collect();
    ensure!(
        (1..=2).contains(&ids.len()) && ids.iter().all(|v| oid(v)),
        "Unsupported merge history."
    );
    Ok(ids)
}

pub(super) fn prove(
    c: &Transport,
    local: &preview::Local,
    remote: &Remote,
    approved: Option<(&str, &str)>,
    combined: Option<&publication::combined::Proof>,
) -> Result<Integration> {
    let rounds: Vec<_> = local
        .rounds
        .iter()
        .map(|r| (r.parent.as_str(), r.commit.as_str()))
        .collect();
    let proof = prove_result(
        c,
        local.source(),
        &rounds,
        remote,
        approved,
        combined
            .map(|proof| {
                proof
                    .point
                    .combined_tree
                    .as_deref()
                    .context("Missing approved tree.")
            })
            .transpose()?,
    )?;
    local.check_input(c, &proof.parent)?;
    Ok(proof)
}

#[cfg(test)]
pub(super) fn prove_history(
    c: &Transport,
    source: &str,
    rounds: &[(&str, &str)],
    remote: &Remote,
    approved: Option<(&str, &str)>,
) -> Result<Integration> {
    prove_result(c, source, rounds, remote, approved, None)
}

pub(super) fn prove_result(
    c: &Transport,
    source: &str,
    rounds: &[(&str, &str)],
    remote: &Remote,
    approved: Option<(&str, &str)>,
    combined_tree: Option<&str>,
) -> Result<Integration> {
    let base = rounds.first().context("Missing reviewed base.")?.0;
    let head = rounds.last().context("Missing reviewed revision.")?.1;
    let pr = remote.pr.as_ref().context("Missing pull request.")?;
    let result = pr
        .merged
        .as_ref()
        .context("GitHub has not confirmed a merge.")?;
    ensure!(
        !pr.open && pr.head == head && remote.head.as_deref().is_none_or(|h| h == head),
        "The linked branch changed."
    );
    c.git.run(
        &c.root,
        &["merge-base", "--is-ancestor", result, &remote.target],
    )?;
    let direct = parents(c, result)?;
    let expected = if let Some(tree) = combined_tree {
        ensure!(
            direct.len() == 1
                && approved == Some((direct[0].as_str(), "squash"))
                && oid(tree)
                && c.git.run(&c.root, &["log", "-1", "--format=%T", result])?
                    == format!("{tree}\n").as_bytes(),
            "The squash parent or combined tree differs from approval."
        );
        delta(c, &direct[0], result)?
    } else {
        delta(c, base, head)?
    };
    ensure!(!expected.is_empty(), "No effective task changes.");
    let mut parent = direct[0].clone();
    let method = if combined_tree.is_some() {
        "squash"
    } else if direct.len() == 2 {
        ensure!(direct[1] == head, "Unexpected merge parent.");
        "merge"
    } else if rounds.len() == 1 && approved.is_none() {
        bail!("GitHub did not identify whether this single revision was squashed or rebased. Inspect the pull request on GitHub. Integration remains unverified.")
    } else if delta(c, &parent, result)? == expected && approved.is_none_or(|(_, m)| m != "rebase")
    {
        "squash"
    } else {
        let mut tip = result.clone();
        for &(from, to) in rounds.iter().rev() {
            let prior = parents(c, &tip)?;
            ensure!(
                prior.len() == 1 && delta(c, &prior[0], &tip)? == delta(c, from, to)?,
                "Rebased changes differ from review."
            );
            tip = prior[0].clone();
        }
        parent = tip;
        "rebase"
    };
    ensure!(
        approved.is_none_or(|(base, m)| base == parent && m == method)
            && delta(c, &parent, result)? == expected,
        "The merged target or changes differ from approval."
    );
    c.git
        .run(&c.root, &["merge-base", "--is-ancestor", source, &parent])?;
    let mut effects = Vec::new();
    let mut parts = std::str::from_utf8(&expected)?.split_terminator('\0');
    while let Some(header) = parts.next() {
        let path = parts.next().context("Missing merged path.")?;
        let fields: Vec<_> = header.trim_start_matches(':').split_whitespace().collect();
        ensure!(
            fields.len() == 5 && safe_path(path) && effects.len() < 256,
            "Unsupported merged path."
        );
        let entry = |mode: &str, id: &str| (mode != "000000").then(|| format!("{mode} blob {id}"));
        if result != &remote.target {
            ensure!(
                c.git.run(&c.root, &["ls-tree", result, "--", path])?
                    == c.git
                        .run(&c.root, &["ls-tree", &remote.target, "--", path])?,
                "Merged files changed on the target."
            );
        }
        effects.push(Effect {
            path: path.into(),
            before: entry(fields[0], fields[2]),
            after: entry(fields[1], fields[3]),
        });
    }
    let tree = |id: &str| -> Result<String> {
        let value = String::from_utf8(c.git.run(&c.root, &["log", "-1", "--format=%T", id])?)?;
        ensure!(oid(value.trim()), "Unknown merged tree.");
        Ok(value.trim().into())
    };
    Ok(Integration {
        commit: result.clone(),
        tree: tree(result)?,
        before_tree: tree(&parent)?,
        parent,
        method: method.into(),
        effects,
    })
}

// Keep stricter observations out of the desktop policy and its persisted digest.
pub(super) const CONSTRAINED: &str = "query Constrained($repo:ID!, $base:String!, $head:String!, $number:Int!, $linked:Boolean!){
  viewer{login databaseId}
  node(id:$repo){... on Repository{
    id databaseId nameWithOwner visibility viewerPermission isArchived isDisabled isFork mergeCommitAllowed
    base:ref(qualifiedName:$base){name prefix target{oid}}
    head:ref(qualifiedName:$head){name prefix target{oid}}
    pullRequest(number:$number) @include(if:$linked){
      id fullDatabaseId number state merged isDraft isCrossRepository headRefName baseRefName
      headRefOid baseRefOid headRepository{id} baseRepository{id} title body
      mergeable mergeStateStatus reviewDecision autoMergeRequest{enabledAt}
      isInMergeQueue isMergeQueueEnabled
      commits(last:1){nodes{commit{oid statusCheckRollup{
        state contexts(first:50){totalCount pageInfo{hasNextPage} nodes{
          __typename ... on CheckRun{id status conclusion} ... on StatusContext{id state}
        }}
      }}}}
    }
  }}
}";

pub(super) fn green(rollup: &Value) -> bool {
    let contexts = &rollup["contexts"];
    let mut ids = std::collections::HashSet::new();
    rollup["state"] == "SUCCESS"
        && contexts["pageInfo"]["hasNextPage"] == false
        && contexts["nodes"].as_array().is_some_and(|nodes| {
            (1..=50).contains(&nodes.len())
                && contexts["totalCount"] == nodes.len()
                && nodes.iter().all(|c| {
                    c["id"]
                        .as_str()
                        .is_some_and(|id| !id.is_empty() && ids.insert(id))
                        && match c["__typename"].as_str() {
                            Some("CheckRun") => {
                                c["status"] == "COMPLETED" && c["conclusion"] == "SUCCESS"
                            }
                            Some("StatusContext") => c["state"] == "SUCCESS",
                            _ => false,
                        }
                })
        })
}

pub(super) fn constrained(
    client: &Transport,
    remote: &Remote,
    local: &preview::Local,
    merge: bool,
) -> Result<String> {
    let data = client.graph(CONSTRAINED, json!({
        "repo": remote.node, "base": format!("refs/heads/{}", local.target),
        "head": format!("refs/heads/{}", local.branch),
        "number": remote.pr.as_ref().map_or(1, |pr| pr.number), "linked": remote.pr.is_some()
    }))?.context("Missing repository permissions.")?;
    let repo = &data["node"];
    let matches_ref = |value: &Value, name: &str, oid: &str| {
        value["prefix"] == "refs/heads/" && value["name"] == name && value["target"]["oid"] == oid
    };
    ensure!(
        data["viewer"]["login"] == remote.actor
            && data["viewer"]["databaseId"] == remote.actor_id
            && repo["id"] == remote.node
            && repo["databaseId"] == remote.repo_id
            && repo["nameWithOwner"] == local.repository
            && repo["visibility"] == remote.visibility.to_ascii_uppercase()
            && repo["isArchived"] == false
            && repo["isDisabled"] == false
            && repo["isFork"] == false
            && matches!(
                repo["viewerPermission"].as_str(),
                Some("WRITE" | "MAINTAIN" | "ADMIN")
            )
            && remote.target == local.base
            && matches_ref(&repo["base"], &local.target, &local.base)
            && match &remote.head {
                Some(head) => matches_ref(&repo["head"], &local.branch, head),
                None => repo.get("head") == Some(&Value::Null),
            },
        "Review repository access and branches."
    );
    let p = &repo["pullRequest"];
    if let Some(pr) = &remote.pr {
        ensure!(
            p["id"] == pr.node
                && github::pull_id(&p["fullDatabaseId"])? == pr.id
                && p["number"] == pr.number
                && p["headRepository"]["id"] == remote.node
                && p["baseRepository"]["id"] == remote.node
                && p["headRefName"] == local.branch
                && p["headRefOid"] == pr.head
                && p["baseRefName"] == local.target
                && p["baseRefOid"] == local.base
                && p["state"] == "OPEN"
                && p["merged"] == false
                && p["isCrossRepository"] == false
                && p["title"] == pr.title
                && p["body"] == pr.body
                && p.get("autoMergeRequest") == Some(&Value::Null)
                && p["isInMergeQueue"] == false,
            "Review the linked pull request."
        );
    }
    if merge {
        let commits = &p["commits"]["nodes"];
        ensure!(
            remote.pr.is_some()
                && repo["viewerPermission"] == "WRITE"
                && repo["mergeCommitAllowed"] == true
                && p["isDraft"] == false
                && p["isMergeQueueEnabled"] == false
                && p["reviewDecision"] == "APPROVED"
                && p["mergeable"] == "MERGEABLE"
                && p["mergeStateStatus"] == "CLEAN"
                && p["headRefOid"] == local.head
                && commits.as_array().is_some_and(|nodes| nodes.len() == 1)
                && commits[0]["commit"]["oid"] == local.head
                && green(&commits[0]["commit"]["statusCheckRollup"]),
            "Review the approved head and all required checks."
        );
    }
    json_hash(&data)
}
