use super::*;
use transport::Transport;

const CREATE: &str = "mutation Create($input:CreatePullRequestInput!){createPullRequest(input:$input){pullRequest{id fullDatabaseId number headRefName baseRefName repository{id}}}}";

pub(super) enum Mutation<T> {
    NotSent,
    Refused,
    Reply(T),
}

#[derive(Serialize, PartialEq, Clone)]
pub(super) struct Remote {
    pub repo_id: u64,
    pub node: String,
    pub actor: String,
    pub actor_id: u64,
    pub visibility: String,
    pub methods: Vec<String>,
    pub target: String,
    pub head: Option<String>,
    pub pr: Option<Pull>,
}

#[derive(Serialize, PartialEq, Clone)]
pub(super) struct Pull {
    pub node: String,
    pub merged: Option<String>,
    pub id: u64,
    pub number: u64,
    pub head: String,
    pub open: bool,
    pub title: String,
    pub body: String,
}

fn node(v: &Value) -> Result<String> {
    Ok(v.as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 256
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+/-_=".contains(&b))
        })
        .context("Missing GitHub node identity.")?
        .to_owned())
}

fn number(v: &Value) -> Result<u64> {
    v.as_u64()
        .filter(|n| *n > 0 && *n <= i64::MAX as u64)
        .context("Missing GitHub identity.")
}

pub(super) fn pull_id(value: &Value) -> Result<u64> {
    let raw = value.as_str().context("Missing pull request identity.")?;
    raw.parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && *n <= i64::MAX as u64 && n.to_string() == raw)
        .context("Invalid pull request identity.")
}

impl Transport {
    pub fn observe(&self, target: &str, branch: &str) -> Result<Remote> {
        self.observe_while(target, branch, &|| true)
    }

    pub fn observe_while(
        &self,
        target: &str,
        branch: &str,
        allowed: &dyn Fn() -> bool,
    ) -> Result<Remote> {
        ensure!(
            task_branch(branch) && workspace::branch::valid(target),
            "Invalid publication branch."
        );
        let user = self.api("user", allowed)?;
        let actor = user["login"]
            .as_str()
            .filter(|s| login(s))
            .context("Check GitHub CLI sign-in.")?;
        let actor_id = number(&user["id"])?;
        let repo = self.api(&format!("repos/{}", self.repository), allowed)?;
        let repo_id = number(&repo["id"])?;
        let visibility = repo["visibility"]
            .as_str()
            .filter(|s| matches!(*s, "public" | "private" | "internal"))
            .context("Confirm repository visibility.")?;
        ensure!(
            repo["full_name"] == self.repository
                && repo["permissions"]["push"] == true
                && repo["archived"] == false
                && repo["disabled"] == false,
            "Check the repository name and push permission."
        );
        let methods = [
            ("merge", "allow_merge_commit"),
            ("squash", "allow_squash_merge"),
            ("rebase", "allow_rebase_merge"),
        ]
        .into_iter()
        .filter(|(_, key)| repo[*key] == true)
        .map(|(name, _)| name.to_owned())
        .collect();
        let (base, head) = self.refs_while(target, branch, allowed)?;
        let owner = self.repository.split_once('/').context("Missing owner.")?.0;
        let list = self.api(
            &format!(
                "repos/{}/pulls?state=all&head={owner}%3A{}&per_page=2",
                self.repository,
                branch.replace('/', "%2F")
            ),
            allowed,
        )?;
        let items = list.as_array().context("Check pull requests.")?;
        ensure!(
            items.len() <= 1,
            "Several pull requests use this branch. Review them on GitHub."
        );
        let pr = if let Some(p) = items.first() {
            let n = number(&p["number"])?;
            ensure!(
                p["head"]["repo"]["id"] == repo_id
                    && p["base"]["repo"]["id"] == repo_id
                    && p["head"]["repo"]["full_name"] == self.repository
                    && p["base"]["repo"]["full_name"] == self.repository
                    && p["head"]["ref"] == branch
                    && p["base"]["ref"] == target
                    && p["base"]["sha"].as_str().is_some_and(oid)
                    && p["user"]["id"] == actor_id
                    && p["user"]["login"] == actor
                    && p["html_url"] == format!("https://github.com/{}/pull/{n}", self.repository)
                    && matches!(p["state"].as_str(), Some("closed" | "open")),
                "The pull request identity or target changed."
            );
            let sha = p["head"]["sha"]
                .as_str()
                .filter(|v| oid(v))
                .context("Missing pull request revision.")?;
            let title = p["title"].as_str().context("Missing pull request title.")?;
            let body = if p.get("body") == Some(&Value::Null) {
                ""
            } else {
                p["body"].as_str().context("Invalid description.")?
            };
            ensure!(
                valid_text(title, body, None),
                "Review the pull request text on GitHub."
            );
            Some(Pull {
                node: node(&p["node_id"])?,
                merged: match p.get("merged_at") {
                    Some(Value::Null) => None,
                    Some(Value::String(date)) if !date.is_empty() && p["state"] == "closed" => {
                        Some(
                            p["merge_commit_sha"]
                                .as_str()
                                .filter(|s| oid(s))
                                .context("Missing merge commit.")?
                                .into(),
                        )
                    }
                    _ => bail!("Unknown merge status."),
                },
                id: number(&p["id"])?,
                number: n,
                head: sha.into(),
                open: p["state"] == "open",
                title: title.into(),
                body: body.into(),
            })
        } else {
            None
        };
        Ok(Remote {
            node: node(&repo["node_id"])?,
            repo_id,
            actor: actor.into(),
            actor_id,
            visibility: visibility.into(),
            methods,
            target: base,
            head,
            pr,
        })
    }

    pub fn open(
        &self,
        repository_id: &str,
        branch: &str,
        target: &str,
        title: &str,
        body: &str,
        gate: Option<&git::Gate<'_>>,
    ) -> Result<Mutation<(u64, u64, String)>> {
        ensure!(
            task_branch(branch)
                && workspace::branch::valid(target)
                && valid_text(title, body, None),
            "Review the pull request."
        );
        let response = match self.mutate(CREATE,
            json!({"input":{"repositoryId":repository_id,"headRefName":branch,"baseRefName":target,"title":title,"body":body,"maintainerCanModify":false}}), gate)? {
            Mutation::Reply(response) => response,
            Mutation::Refused => return Ok(Mutation::Refused),
            Mutation::NotSent => return Ok(Mutation::NotSent),
        };
        let response = &response["createPullRequest"]["pullRequest"];
        ensure!(
            response["repository"]["id"] == repository_id
                && response["headRefName"] == branch
                && response["baseRefName"] == target,
            "Confirm the created pull request."
        );
        Ok(Mutation::Reply((
            pull_id(&response["fullDatabaseId"])?,
            number(&response["number"])?,
            node(&response["id"])?,
        )))
    }

    pub fn graph(&self, query: &'static str, variables: Value) -> Result<Option<Value>> {
        ensure!(query.starts_with("query "), "Expected an observation.");
        self.graph_response(query, variables, &mut git::Launch::default())
    }

    pub fn mutate(
        &self,
        query: &'static str,
        variables: Value,
        gate: Option<&git::Gate<'_>>,
    ) -> Result<Mutation<Value>> {
        ensure!(
            matches!(query, CREATE | merge::MERGE),
            "Unsupported mutation."
        );
        let mut launch = git::Launch {
            gate,
            started: false,
        };
        let result = self.graph_response(query, variables, &mut launch);
        if !launch.started {
            return Ok(Mutation::NotSent);
        }
        Ok(match result? {
            None => Mutation::Refused,
            Some(data) => Mutation::Reply(data),
        })
    }

    fn graph_response(
        &self,
        query: &'static str,
        variables: Value,
        launch: &mut git::Launch<'_>,
    ) -> Result<Option<Value>> {
        let Some(mut reply) = self.response(
            "graphql",
            Some(&json!({"query":query,"variables":variables})),
            launch,
            &|| true,
        )?
        else {
            return Ok(None);
        };
        if let Some(errors) = reply.get("errors") {
            let mutation = match query {
                merge::MERGE => "mergePullRequest",
                CREATE => "createPullRequest",
                _ => bail!("GitHub could not confirm the pull request policy."),
            };
            let refused = reply.get("data").is_none_or(|data| {
                data.is_null()
                    || data.as_object().is_some_and(|fields| {
                        fields.len() == 1 && fields.get(mutation).is_some_and(Value::is_null)
                    })
            }) && errors.as_array().is_some_and(|list| {
                !list.is_empty()
                    && list.iter().all(|error| {
                        matches!(
                            error["type"].as_str(),
                            Some("FORBIDDEN" | "UNAUTHORIZED" | "UNPROCESSABLE" | "VALIDATION")
                        ) && error
                            .get("path")
                            .is_none_or(|path| path == &json!([mutation]))
                    })
            });
            ensure!(
                refused,
                "GitHub did not confirm the operation. Refresh before continuing."
            );
            return Ok(None);
        }
        ensure!(
            reply["data"].is_object(),
            "GitHub could not confirm this operation. Refresh the pull request."
        );
        Ok(Some(reply["data"].take()))
    }
}
