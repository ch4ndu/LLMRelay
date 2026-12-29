use super::*;
use github::Remote;
use journal::Record;
use preview::Local;
use publication::combined;
use std::sync::atomic::Ordering;
use transport::Transport;

pub(super) struct Review {
    pub policy: Option<merge::Policy>,
    combined: Option<combined::Proof>,
    confirmation: Option<combined::Confirmation>,
    settling: bool,
    integration: Option<merge::Integration>,
    pub local: Local,
    pub client: Transport,
    pub remote: Remote,
    pub view: Value,
    interrupted_hook: Option<Record>,
}

pub(super) fn latest<'a>(history: &'a [Record], task: &str) -> Option<&'a Record> {
    history.iter().rev().find(|r| r.target.task_id == task)
}

pub(super) fn decision(
    previous: Option<&Record>,
    remote: &Remote,
    head: &str,
) -> (&'static str, &'static str, Option<&'static str>) {
    let conflict = (
        "conflict",
        "The remote branch or pull request does not match this task.",
        None,
    );
    let Some(p) = previous else {
        return if remote.head.is_none() && remote.pr.is_none() {
            (
                "ready",
                "Push the reviewed commits and create a pull request. GitHub may run CI.",
                Some("create"),
            )
        } else {
            conflict
        };
    };
    if p.repo_id != remote.repo_id
        || p.repo_node != remote.node
        || remote
            .pr
            .as_ref()
            .is_some_and(|pr| p.pr_id.is_some() && p.pr_node.as_ref() != Some(&pr.node))
        || p.actor_id != remote.actor_id
        || p.actor != remote.actor
        || p.visibility != remote.visibility
    {
        return conflict;
    }
    if p.pending() {
        if p.action == "rework" {
            return (
                "interrupted",
                "Restore the local changes request and task history.",
                None,
            );
        }
        if matches!(p.state.as_str(), "merging" | "queued") {
            return (
                "interrupted",
                "Check the outstanding merge on GitHub. Nothing will be resent.",
                None,
            );
        }
        if p.state == "interrupted" {
            let unchanged = p.published == remote.head
                && p.head == head
                && match &remote.pr {
                    None => p.action == "create" && p.pr_id.is_none() && remote.head.is_none(),
                    Some(pr) => {
                        p.action == "update"
                            && pr.open
                            && Some(pr.id) == p.pr_id
                            && Some(pr.number) == p.number
                            && Some(&pr.head) == remote.head.as_ref()
                            && json_hash(&(&pr.title, &pr.body)).ok().as_ref() == Some(&p.text_hash)
                    }
                };
            return if unchanged {
                ("interrupted","Confirm the unchanged task branch and pull request to clear the interrupted check. Review the current target before approving another push.",Some("refresh"))
            } else {
                conflict
            };
        }
        if remote.head.as_deref() != Some(&p.head)
            || (remote.target != p.target_head
                && !matches!(p.state.as_str(), "pushing" | "updating" | "creating"))
            || head != p.head
        {
            return (
                "interrupted",
                "The previous operation is unconfirmed. Check GitHub before continuing.",
                None,
            );
        }
        return match &remote.pr {
            Some(pr)
                if pr.open
                    && pr.head == p.head
                    && (p.state != "creating"
                        || json_hash(&(&pr.title, &pr.body)).ok().as_ref()
                            == Some(&p.text_hash))
                    && ((p.pr_id == Some(pr.id) && p.number == Some(pr.number))
                        || (p.state == "creating" && p.pr_id.is_none())) =>
            {
                (
                    "interrupted",
                    "Confirm the observed pull request without sending it again.",
                    Some("refresh"),
                )
            }
            None if p.state == "pushing" && p.pr_id.is_none() => (
                "interrupted",
                "Confirm the observed task branch without pushing again.",
                Some("refresh"),
            ),
            _ => (
                "interrupted",
                "The pull request outcome is unknown. Refresh after checking GitHub.",
                None,
            ),
        };
    }
    if p.state == "failed" && p.published.is_none() && remote.head.is_none() && remote.pr.is_none()
    {
        return (
            "ready",
            "No push was completed. Review the previous attempt before approving again.",
            Some("create"),
        );
    }
    if p.published != remote.head || remote.head.is_none() {
        return conflict;
    }
    match &remote.pr {
        None if p.number.is_none() && remote.head.as_deref() == Some(head) => (
            "pushed",
            "The branch was pushed. Confirm creation of the pull request.",
            Some("open"),
        ),
        Some(pr)
            if p.number == Some(pr.number)
                && p.pr_id == Some(pr.id)
                && Some(&pr.head) == remote.head.as_ref() =>
        {
            if !pr.open {
                (
                    "closed",
                    "The pull request is closed. No further push is available.",
                    None,
                )
            } else if pr.head == head {
                (
                    "open",
                    "The pull request is open. Merge requires a separate decision.",
                    None,
                )
            } else {
                (
                    "ready",
                    "Push the new verified commits to the existing pull request.",
                    Some("update"),
                )
            }
        }
        _ => conflict,
    }
}

pub(super) fn confirmed_closed(previous: &Record, remote: &Remote) -> bool {
    let Some(pr) = &remote.pr else {
        return false;
    };
    if pr.open
        || pr.merged.is_some()
        || previous.pr_id != Some(pr.id)
        || previous.number != Some(pr.number)
        || previous.pr_node.as_ref() != Some(&pr.node)
    {
        return false;
    }
    // Closing the PR at the old tip cannot settle an in-flight branch update.
    if matches!(previous.state.as_str(), "pushing" | "updating") {
        return previous.state == "updating"
            && previous.head == pr.head
            && remote.head.as_ref() == Some(&pr.head);
    }
    previous.published.as_ref() == Some(&pr.head)
        && remote.head.as_ref().is_none_or(|head| head == &pr.head)
}

pub(super) fn require_destination(
    history: &[Record],
    task: &str,
    remote: &Remote,
    branch: &str,
    target: &str,
) -> Result<()> {
    require_no_conflict(history, task, remote, branch, target)?;
    if let Some(prior) = latest(history, task).filter(|r| r.state == "rework") {
        let pr = remote
            .pr
            .as_ref()
            .context("Check the original pull request on GitHub.")?;
        ensure!(
            prior.action == "rework"
                && prior.branch == branch
                && prior.target_branch == target
                && prior.published.as_ref() == Some(&prior.head)
                && remote.head.as_ref() == Some(&prior.head)
                && pr.head == prior.head
                && pr.open
                && pr.merged.is_none()
                && prior.pr_id == Some(pr.id)
                && prior.number == Some(pr.number)
                && prior.pr_node.as_ref() == Some(&pr.node)
                && prior.text_hash == json_hash(&(&pr.title, &pr.body))?,
            "The original pull request changed. Check GitHub and compare again."
        );
    }
    Ok(())
}

fn require_no_conflict(
    history: &[Record],
    task: &str,
    remote: &Remote,
    branch: &str,
    target: &str,
) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for other in history.iter().rev() {
        if !seen.insert(&other.target.task_id) || other.target.task_id == task || !other.pending() {
            continue;
        }
        if other.repo_id == remote.repo_id || other.repo_node == remote.node {
            ensure!(
                other.branch != branch
                    && other.branch != target
                    && other.target_branch != branch
                    && !(matches!(other.state.as_str(), "merging" | "queued")
                        && other.target_branch == target),
                "Resolve the pending operation on this GitHub branch or merge target first."
            );
        }
    }
    Ok(())
}

pub(super) fn review(
    app: &Application,
    q: &Query,
    history: &[Record],
    portable: Option<(&mut service::Inventory, &dyn service::Policy)>,
) -> Result<Review> {
    let t = &q.target;
    workspace::cleanup::require_live(&*app.store.lock()?, &t.task_id)?;
    let p = latest(history, &t.task_id);
    let prior = p
        .filter(|r| portable.is_none() && r.target == *t)
        .map(|r| r.id.as_str());
    let local = preview::read(app, t, prior)?;
    let policy = portable.as_ref().map(|(_, policy)| *policy);
    let allowed = || !app.is_draining() && policy.is_none_or(|p| p.allowed());
    ensure!(
        allowed()
            && (policy.is_none() || local.trip && local.hook.is_none() && local.input.is_none()),
        "Review this result locally."
    );
    if let Some(r) = p {
        ensure!(
            r.state != "merged" && !(r.state == "rework" && r.target == *t),
            "Review the latest task result."
        );
        ensure!(
            r.registration == local.registration
                && r.repository == local.repository
                && r.repository_identity
                    .as_ref()
                    .is_none_or(|id| id == &local.repo.identity)
                && r.branch == local.branch
                && r.target_branch == local.target
                && r.base == local.base
                && r.selected_input == local.input
                && r.target.project_id == t.project_id,
            "Restore the original publication destination."
        );
        if r.target.attempt_id == t.attempt_id {
            ensure!(
                r.target == *t && r.generation == local.generation && r.head == local.head,
                "Review the accepted revision linked to this publication."
            );
        } else {
            ensure!(
                r.completed_rework(
                    &*app.store.lock()?,
                    &t.attempt_id,
                    &local.generation,
                    &local.head,
                )?,
                "Check the completed local revision and its original pull request."
            );
        }
    }
    let client = Transport::new(&local.repo, &app.paths, &local.repository)?;
    ensure!(
        round::Policy::inspect(&client.git)?.key()? == local.policy,
        "Review changed Git settings and commit hooks."
    );
    ensure!(
        local.hook.is_none() || client.git.hook_client.is_some(),
        "Review pre-push hook support in the installed Git client."
    );
    let remote = client.observe_while(&local.target, &local.branch, &allowed)?;
    require_no_conflict(history, &t.task_id, &remote, &local.branch, &local.target)?;
    ensure!(
        p.is_none_or(|r| r.repo_id == remote.repo_id
            && r.repo_node == remote.node
            && r.actor_id == remote.actor_id
            && r.actor == remote.actor
            && r.visibility == remote.visibility),
        "The GitHub account, repository or visibility changed. Check the linked destination."
    );
    let (title, body) = if let Some(pr) = &remote.pr {
        ensure!(
            p.is_some_and(|r| (r.pr_id == Some(pr.id)
                && r.number == Some(pr.number)
                && r.pr_node.as_ref() == Some(&pr.node))
                || (r.state == "creating"
                    && r.pr_id.is_none()
                    && r.head == pr.head
                    && json_hash(&(&pr.title, &pr.body)).ok().as_ref() == Some(&r.text_hash))),
            "The pull request is not linked to this task."
        );
        ensure!(q.title.as_ref().is_none_or(|v|v==&pr.title)
            && q.body.as_ref().is_none_or(|v|v==&pr.body),
            "The pull request text changed. Refresh from GitHub to review the current title and description.");
        (pr.title.as_str(), pr.body.as_str())
    } else {
        (
            q.title.as_deref().unwrap_or("Task changes"),
            q.body.as_deref().unwrap_or(""),
        )
    };
    local.excluded.check(title.as_bytes())?;
    local.excluded.check(body.as_bytes())?;
    if let Some(previous) = p.filter(|r| r.state == "interrupted" && r.action != "rework") {
        previous.require_stopped_hook()?;
    }
    ensure!(
        policy.is_none() || local.base == remote.target,
        "Review the changed base."
    );
    let settling = local.confirmation.is_some()
        || p.is_some_and(Record::pending)
        || remote.pr.as_ref().is_some_and(|pr| !pr.open);
    let reader = Store::open_current_readonly(&app.paths.database)?;
    let combined = if settling {
        ensure!(policy.is_none(), "Check publication on the Mac.");
        p.and_then(|prior| prior.combined.clone())
    } else {
        combined::inspect(
            &*reader.lock()?,
            t,
            &local,
            &client,
            &remote,
            p,
            policy.is_some(),
        )?
    };
    let checkout = if !settling {
        combined
            .as_ref()
            .map(|proof| proof.checkout(app, &*reader.lock()?))
            .transpose()?
    } else {
        None
    };
    let (files, mut commits) = preview::inventory(
        &client,
        &local,
        &remote,
        checkout.as_ref(),
        settling && combined.is_some(),
        allowed,
        portable,
    )?;
    let (mut state, mut reason, action) = decision(p, &remote, &local.head);
    if action == Some("update") {
        ensure!(
            local
                .rounds
                .iter()
                .any(|r| Some(&r.commit) == remote.head.as_ref()),
            "The published head is outside this task."
        );
        let published = commits
            .iter()
            .position(|v| v["commit"] == json!(remote.head))
            .context("Missing published revision.")?;
        commits.drain(..=published);
    }
    let methods = remote
        .methods
        .iter()
        .filter(|method| combined.is_none() || method.as_str() == "squash")
        .cloned()
        .collect::<Vec<_>>();
    ensure!(
        combined.is_none() || settling || !methods.is_empty(),
        "This comparison requires squash. Check the GitHub merge settings."
    );
    let mut method = q.method.as_ref().or(methods.first());
    if settling && combined.is_some() {
        method = p.and_then(|prior| prior.method.as_ref());
    }
    ensure!(
        settling && combined.is_some() || method.is_none_or(|m| methods.contains(m)),
        "Refresh the available merge methods."
    );
    let hooks: Vec<_> = local
        .hook
        .iter()
        .map(|b| format!("Run pre-push offline after approval ({})", digest(b)))
        .collect();
    let number = remote.pr.as_ref().map(|v| v.number);
    let mut actions: Vec<_> = action.into_iter().collect();
    let mut checks = local.checks.clone();
    let mut reviews = local.reviews.clone();
    let mut merge_policy = None;
    let mut integration = None;
    let mut confirmation = None;
    if let (Some(previous), Some(pr)) = (p, &remote.pr) {
        if pr.merged.is_some() {
            ensure!(
                previous.published.as_ref() == Some(&local.head)
                    && previous.pr_id == Some(pr.id)
                    && previous.head == local.head
                    && previous.target == *t,
                "Refresh the verified published revision."
            );
            let approved = if combined.is_some() {
                ensure!(
                    previous.action == "merge"
                        && matches!(previous.state.as_str(), "merging" | "queued")
                        && previous.text_hash == json_hash(&(&pr.title, &pr.body))?,
                    "No confirmed squash request matches this GitHub result."
                );
                Some((previous.target_head.as_str(), "squash"))
            } else {
                None
            };
            let proof = merge::prove(&client, &local, &remote, approved, combined.as_ref())?;
            if matches!(previous.state.as_str(), "merging" | "queued") {
                ensure!(
                    previous.target_head == proof.parent
                        && previous.method.as_ref() == Some(&proof.method),
                    "The merged target or method differs from approval."
                );
            }
            ensure!(
                q.method.as_ref().is_none_or(|m| m == &proof.method),
                "Refresh to inspect the observed merge method."
            );
            if combined.is_none() {
                method = methods.iter().find(|m| **m == proof.method);
            } else {
                let db = reader.lock()?;
                let observed = combined::Confirmation::observe(&db, previous, &proof)?;
                observed.inspect(app, &db, &local, &client, &proof)?;
                confirmation = Some(observed);
            }
            integration = Some(proof);
            state = "interrupted";
            reason="Confirm the observed GitHub merge and its verified changes. No remote write is needed.";
            actions = vec!["refresh"];
        } else if confirmed_closed(previous, &remote) {
            state = "closed";
            reason = "This pull request closed without merging. The task remains unmerged.";
            actions.clear();
            if previous.state != "closed" {
                actions.push("refresh");
            }
        } else if matches!(previous.state.as_str(), "merging" | "queued") {
            actions.clear();
            state = if !pr.open {
                "closed"
            } else if previous.state == "queued" {
                "queued"
            } else {
                "interrupted"
            };
            reason="Check the outstanding merge on GitHub. Refresh to confirm the result. Nothing will be resent.";
        } else if local.confirmation.is_some() && state == "open" {
            reason =
                "The pull request is still open. Check GitHub and refresh to confirm its outcome.";
        } else if action == Some("update") {
            let current = merge::policy(&client, &remote, &local)?;
            checks.push(current.check.into());
            reviews.push(current.review.into());
            if !current.can_rework {
                actions.clear();
                reason = "Resolve the merge queue on GitHub before updating this pull request.";
            }
            merge_policy = Some(current);
        } else if state == "open" && previous.published.as_ref() == Some(&local.head) {
            let current = merge::policy(&client, &remote, &local)?;
            if current.linear && q.method.is_none() {
                method = methods.iter().find(|m| m.as_str() != "merge");
            }
            checks.push(current.check.into());
            reviews.push(current.review.into());
            if let Some(hold) = current.hold {
                reason = hold;
            } else if current.linear && method.map(String::as_str) == Some("merge") {
                reason =
                    "The target requires linear history. Choose squash or rebase if available.";
            } else if method.is_some() && !files.is_empty() {
                actions.push("merge");
                reason="Review the target and method. Approving merge does not submit a GitHub review.";
            } else {
                reason = "No supported merge method or effective change is available.";
            }
            if current.can_rework {
                if combined.is_some() {
                    reviews.push("You can request changes only on the original task base.".into());
                } else if publication_history::can_request_changes(
                    &*reader.lock()?,
                    previous,
                    t,
                    &local,
                )? {
                    actions.push("rework");
                } else {
                    reviews.push("You cannot request changes because the saved pull request history is incomplete or inconsistent.".into());
                }
            }
            merge_policy = Some(current);
        }
    }
    if settling {
        actions.retain(|action| *action == "refresh");
    }
    if local.confirmation.is_some() {
        if matches!(action, Some("create" | "open" | "update")) {
            reason = "Local work is complete. Check the task branch and pull request on GitHub.";
        }
        if integration.is_some()
            && confirmation.is_none()
            && combined::current(&*reader.lock()?, &t.attempt_id, combined.as_ref()).is_err()
        {
            actions.clear();
            reason = "GitHub reports a merge. Check the original target and approval before confirming it.";
        }
    }
    if let Some(proof) = combined.as_ref().filter(|_| !settling) {
        if action == Some("create") {
            reason = "Push the reviewed commits. Then choose Finish creating PR to open the pull request.";
        }
        let tree = proof
            .point
            .combined_tree
            .as_deref()
            .context("Missing approved tree.")?;
        checks.push(format!(
            "Approved combined tree {tree}. Only squash is available."
        ));
    }
    if actions
        .iter()
        .any(|a| matches!(*a, "create" | "open" | "update" | "merge"))
    {
        checks.push("GitHub can change the target during publication. AgentPane checks the result before confirming integration.".into());
    }
    let mut view = json!({"target":t,"state":state,"reason":reason,"actions":actions,"preview":null,
        "selected_input":local.input.as_ref().map(|i|i.public()),
        "repository":local.repository,"actor":remote.actor,"visibility":remote.visibility,"branch":local.branch,
        "base":local.source(),"head":local.head,"target_branch":local.target,"target_head":remote.target,"remote_head":remote.head,
        "pr_number":number,"pr_url":number.map(|n|format!("https://github.com/{}/pull/{n}",local.repository)),
        "pr_head":remote.pr.as_ref().map(|v|&v.head),"title":title,"body":body,"method":method,"methods":methods,
        "files":files,"commits":commits,"checks":checks,"reviews":reviews,"hooks":hooks,
        "progress":p.map(|r|r.progress.clone()).unwrap_or_default(),"operation_id":p.map(|r|&r.id),"merged_commit":null});
    if policy.is_none() && actions.contains(&"create") {
        view["creation_mode"] = json!(if combined.is_some() {
            "push_only"
        } else {
            "push_and_open"
        });
    }
    if actions.contains(&"rework") {
        if let Some(wait) =
            crate::scheduler::run_controls::wait_reason(&*app.store.lock()?, &t.task_id)?
        {
            view["reason"] = json!(format!(
                "{reason} Requested changes will wait for a task place ({wait})."
            ));
        }
    }
    ensure!(
        serde_json::to_vec(&view)?.len() < 2 * 1024 * 1024,
        "The full review exceeds the desktop limit."
    );
    if !actions.is_empty() {
        let key = json_hash(&(
            "pull_request_v5",
            &view,
            &local.key,
            &remote,
            &merge_policy,
            &integration,
            &combined,
            &client.pin,
            &client.git.fingerprint,
        ))?;
        view["preview"] = json!(match &confirmation {
            Some(observed) => json_hash(&(key, &observed.pin))?,
            None => key,
        });
    }
    ensure!(local.unchanged(app, t)?, "The task changed. Refresh.");
    Ok(Review {
        policy: merge_policy,
        combined,
        confirmation,
        settling,
        integration,
        interrupted_hook: p.filter(|r| r.state == "interrupted").cloned(),
        local,
        client,
        remote,
        view,
    })
}

pub(super) fn preview(app: &Application, q: &Query) -> Result<Value> {
    if let Some(active) = app
        .delivery_runner
        .lock()
        .map_err(|_| anyhow::anyhow!("Publication unavailable."))?
        .as_ref()
    {
        if active.target == q.target {
            return Ok(active.view.clone());
        }
    }
    let _lock = acquire(&app.paths.artifacts)?;
    let history = reconcile::history(&app.store, &app.paths)?;
    drop(_lock);
    if let Some(r) = history
        .iter()
        .rev()
        .find(|r| r.target == q.target && matches!(r.state.as_str(), "merged" | "rework"))
    {
        if r.state == "rework" {
            ensure!(
                reconcile::staged_rework(&*app.store.lock()?, r)?,
                "Restore the requested changes and task history."
            );
        } else {
            ensure!(
                dependencies::remote_recorded(&*app.store.lock()?, &r.target.snapshot_id)?,
                "Restore the verified merge history."
            );
        }
        let (title, body) = match (&q.title, &q.body) {
            (Some(title), Some(body)) if json_hash(&(title, body))? == r.text_hash => {
                (title.as_str(), body.as_str())
            }
            _ => ("", ""),
        };
        let mut reason = r.reason.clone();
        if r.state == "rework" {
            if let Some(wait) =
                crate::scheduler::run_controls::wait_reason(&*app.store.lock()?, &q.target.task_id)?
            {
                reason.push_str(&format!(
                    " Requested changes are waiting for a task place ({wait})."
                ));
            }
        }
        return Ok(
            json!({"target":q.target,"state":r.state,"reason":reason,"actions":[],"preview":null,
            "selected_input":r.selected_input.as_ref().map(|i|i.public()),
            "repository":r.repository,"actor":r.actor,"visibility":r.visibility,"branch":r.branch,
            "base":r.selected_input.as_ref().map_or(&r.base, |i| &i.parent),"head":r.head,
            "target_branch":r.target_branch,"target_head":r.target_head,"remote_head":null,"pr_number":r.number,
            "pr_url":r.number.map(|n|format!("https://github.com/{}/pull/{n}",r.repository)),"pr_head":r.published,
            "title":title,"body":body,"method":r.method,
            "methods":r.method.iter().collect::<Vec<_>>(),"files":[],"commits":[],"checks":[],"reviews":[],"hooks":[],
            "progress":r.progress,"operation_id":r.id,"merged_commit":r.integration.as_ref().map(|i|&i.commit)}),
        );
    }
    if q.live {
        let mut current = review(app, q, &history, None)?;
        let Some(prior) = latest(&history, &q.target.task_id).filter(|p| p.pending()) else {
            return Ok(current.view);
        };
        if !current.view["actions"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == "refresh"))
        {
            return Ok(current.view);
        }
        if let Some(link) = app.pending_delivery_link(&prior.target.task_id, &prior.id)? {
            // Review already verified the prior's immutable task and destination identities.
            let mut observed = prior.clone();
            observed.target_head.clone_from(&current.remote.target);
            observed.text_hash = json_hash(&(&current.view["title"], &current.view["body"]))?;
            let (state, _) = current.apply_observation(&mut observed);
            observed.state = state.into();
            if link.observed_outcome(prior, &observed)? == service::Outcome::Unknown {
                current.view["state"] = json!("interrupted");
                current.view["reason"] = json!("The target or linked pull request does not match the original approval. Check GitHub, then refresh the pull request.");
                current.view["actions"] = json!([]);
                current.view["preview"] = Value::Null;
            }
        }
        return Ok(current.view);
    }
    let prior = latest(&history, &q.target.task_id);
    let local = preview::read(
        app,
        &q.target,
        prior
            .filter(|p| p.target == q.target)
            .map(|p| p.id.as_str()),
    )?;
    let (state, reason) = match prior {
        Some(p) if p.state == "queued" => ("queued", p.reason.as_str()),
        Some(p) if p.pending() => (
            "interrupted",
            "Refresh GitHub to confirm the last operation. Nothing will be resent.",
        ),
        Some(p) if p.target == q.target => (p.state.as_str(), p.reason.as_str()),
        _ => (
            "local",
            "Check GitHub to review publication. Nothing has been sent.",
        ),
    };
    Ok(
        json!({"target":q.target,"state":state,"reason":reason,"actions":[],"preview":null,"repository":local.repository,
        "selected_input":local.input.as_ref().map(|i|i.public()),
        "actor":null,"visibility":null,"branch":local.branch,"base":local.source(),"head":local.head,"target_branch":local.target,
        "target_head":null,"remote_head":null,"pr_number":null,"pr_url":null,"pr_head":null,
        "title":q.title.as_deref().unwrap_or(if prior.is_some_and(|r|r.pr_id.is_some()){""}else{"Task changes"}),"body":q.body.as_deref().unwrap_or(""),"method":q.method,
        "methods":[],"files":[],"commits":[],"checks":local.checks,"reviews":local.reviews,"hooks":[],
        "progress":prior.map(|r|r.progress.clone()).unwrap_or_default(),"operation_id":prior.map(|r|&r.id),"merged_commit":null}),
    )
}

impl Review {
    fn admit(&self, db: &Connection, t: &Request) -> Result<()> {
        journal::require_available(db, &self.local.repo.identity, &t.task_id)?;
        if let Some(observed) = &self.confirmation {
            observed.recheck(
                db,
                self.integration
                    .as_ref()
                    .context("Missing squash result.")?,
            )?;
        } else {
            combined::current(db, &t.attempt_id, self.combined.as_ref())?;
        }
        ensure!(
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks t JOIN attempts a ON a.task_id=t.id
                 JOIN task_branch_owners o ON o.attempt_id=a.id
                 JOIN claims c ON c.task_id=t.id AND c.attempt_id=a.id AND c.state=?8
                 WHERE t.id=?1 AND t.version=?2 AND a.id=?3 AND a.accepted_snapshot_id=?4
                   AND a.candidate_hash=?5 AND o.head=?6 AND o.generation=?7 AND o.state='owned')",
                params![
                    t.task_id,
                    self.local.version,
                    t.attempt_id,
                    t.snapshot_id,
                    t.candidate_hash,
                    self.local.head,
                    self.local.generation,
                    if self.local.confirmation.is_some() {
                        "complete"
                    } else {
                        "running"
                    }
                ],
                |r| r.get::<_, bool>(0),
            )?,
            "The accepted revision changed. Refresh."
        );
        checks::evidence(db, t)?;
        Ok(())
    }

    fn check(
        &self,
        app: &Application,
        t: &Request,
        expected: &Remote,
        stop: &AtomicBool,
    ) -> Result<()> {
        ensure!(
            !stop.load(Ordering::Acquire)
                && self.local.unchanged(app, t)?
                && self
                    .client
                    .observe_while(&self.local.target, &self.local.branch, &|| {
                        !stop.load(Ordering::Acquire) && !app.is_draining()
                    })?
                    == *expected
                && round::policy(&self.local.repo, &self.client.root)?.key()? == self.local.policy
                && self.local.unchanged(app, t)?
                && !stop.load(Ordering::Acquire)
                && !app.is_draining(),
            "Publication changed or stopped. Refresh the review."
        );
        if !self.settling || self.integration.is_some() {
            let reader = Store::open_current_readonly(&app.paths.database)?;
            let db = reader.lock()?;
            if let Some(proof) = &self.combined {
                if let Some(observed) = &self.confirmation {
                    observed.inspect(
                        app,
                        &db,
                        &self.local,
                        &self.client,
                        self.integration
                            .as_ref()
                            .context("Missing squash result.")?,
                    )?;
                } else {
                    proof.checkout(app, &db)?;
                }
                ensure!(
                    self.local.unchanged(app, t)?,
                    "The task changed during the combined check. Refresh."
                );
            }
            self.admit(&db, t)?;
            ensure!(
                !stop.load(Ordering::Acquire) && !app.is_draining(),
                "Publication stopped. Refresh to check the outcome."
            );
        }
        Ok(())
    }

    fn hook(
        &self,
        bytes: &[u8],
        stop: &AtomicBool,
        app: &Application,
        r: &mut Record,
    ) -> Result<bool> {
        let client = &self.client;
        let root = &client.root;
        client.git.run(
            root,
            &[
                "update-ref",
                &format!("refs/heads/{}", self.local.branch),
                &self.local.head,
            ],
        )?;
        client.git.run(
            root,
            &[
                "symbolic-ref",
                "HEAD",
                &format!("refs/heads/{}", self.local.branch),
            ],
        )?;
        client
            .git
            .run(root, &["read-tree", "--reset", "-u", "HEAD"])?;
        let hook = root.join(".git/hooks/pre-push");
        fs::create_dir_all(hook.parent().context("Missing hooks.")?)?;
        crate::config::atomic_write_mode(&hook, bytes, Some(0o700))?;
        let input = root.join(".git/push-input");
        let reference = format!("refs/heads/{}", self.local.branch);
        let old = self
            .remote
            .head
            .as_deref()
            .unwrap_or("0000000000000000000000000000000000000000");
        fs::write(
            &input,
            format!("{reference} {} {reference} {old}\n", self.local.head),
        )?;
        let (mut cmd, git) = client.git.hook_command(root)?;
        let url = client.url();
        cmd.args([
            "-p",
            &runners::profile(root, Some((git, &[], "pre-push")))?,
            "/bin/sh",
            ".git/hooks/pre-push",
            &url,
            &url,
        ]);
        let input = fs::File::open(input)?;
        let boot = crate::supervisor::system_boot_identity()?;
        r.hook_session = Some((boot.clone(), None));
        r.save(
            app,
            "interrupted",
            "Pre-push hook outcome unconfirmed. No push has started.",
        )?;
        self.check(app, &r.target, &self.remote, stop)?;
        let passed = runners::run_input(
            cmd,
            input.into(),
            Duration::from_secs(30),
            || !stop.load(Ordering::Acquire) && !app.is_draining(),
            |session| {
                r.hook_session = Some((boot, Some(session)));
                r.save(
                    app,
                    "interrupted",
                    "Checking the pre-push hook. No push has started.",
                )
            },
        )?;
        r.hook_session = None;
        Ok(passed)
    }

    fn apply_observation(&self, r: &mut Record) -> (&'static str, &'static str) {
        let observed = &self.remote;
        if let Some(proof) = &self.integration {
            r.method = Some(proof.method.clone());
            r.integration = Some(proof.clone());
            (
                "merged",
                "Confirmed the observed merge and its changes on the target.",
            )
        } else if observed
            .pr
            .as_ref()
            .is_some_and(|pr| !pr.open && pr.merged.is_none())
        {
            if observed.head.is_some() {
                r.published.clone_from(&observed.head);
            }
            (
                "closed",
                "The pull request closed without merging. The local result is retained.",
            )
        } else if self.interrupted_hook.is_some() {
            (
                "failed",
                "Interrupted pre-push check cleared. Review before approving another push.",
            )
        } else {
            r.published.clone_from(&observed.head);
            if let Some(pr) = &observed.pr {
                r.number = Some(pr.number);
                r.pr_id = Some(pr.id);
                r.pr_node = Some(pr.node.clone());
                ("open", "Confirmed the existing pull request.")
            } else {
                ("pushed", "Confirmed the published task branch.")
            }
        }
    }

    fn perform(
        &self,
        app: &Application,
        c: &Command,
        r: &mut Record,
        stop: &AtomicBool,
        execution: Option<&service::Execution<'_>>,
        previous: Option<&Record>,
    ) -> Result<()> {
        let running = || !stop.load(Ordering::Acquire) && !app.is_draining();
        let handoff = |expected: &Remote, spawn: &mut dyn FnMut() -> Result<()>| {
            if let Some(execution) = execution {
                return execution.launch(app, self, stop, spawn);
            }
            self.check(app, &c.target, expected, stop)?;
            if let Some(policy) = &self.policy {
                ensure!(
                    *policy == merge::policy(&self.client, expected, &self.local)?,
                    "GitHub policy changed. Refresh."
                );
            }
            let (target, head) =
                self.client
                    .refs_while(&self.local.target, &self.local.branch, &running)?;
            ensure!(
                target == expected.target
                    && head == expected.head
                    && preview::local(app, &c.target)?.key == self.local.key,
                "The branches or publication settings changed. Refresh."
            );
            let mut db = app.store.admission_connection()?;
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            self.admit(&tx, &c.target)?;
            Application::require_mobile_settled(&tx, Some(&c.target.task_id))?;
            Application::require_mobile_destination(
                &tx,
                &service::Repository {
                    name: self.local.repository.clone(),
                    id: expected.repo_id,
                    node: expected.node.clone(),
                },
                &c.target.task_id,
            )?;
            ensure!(running(), "Stopped.");
            spawn()?;
            tx.commit()?;
            Ok(())
        };
        let launch = |spawn: &mut dyn FnMut() -> Result<()>| handoff(&self.remote, spawn);
        let dispatch = git::Gate {
            handoff: &launch,
            running: &running,
        };
        let gate = Some(&dispatch);
        let mut observed = self.remote.clone();
        if c.action == "merge" || c.action == "rework" {
            self.check(app, &c.target, &observed, stop)?;
            if c.action == "rework" {
                ensure!(
                    self.policy.as_ref()
                        == Some(&merge::policy(&self.client, &observed, &self.local)?)
                        && !stop.load(Ordering::Acquire),
                    "GitHub policy changed. Refresh."
                );
                let feedback = c
                    .feedback
                    .as_deref()
                    .context("Describe the requested changes.")?;
                self.local.excluded.check(feedback.as_bytes())?;
                let prior = previous.context("Review the original pull request again.")?;
                if publication_history::refused_merge(prior) {
                    ensure!(
                        running() && decision(Some(prior), &observed, &self.local.head).0 == "open",
                        "The pull request changed. Refresh the review."
                    );
                    prior.clone().save(
                        app,
                        "open",
                        "GitHub refused the merge. Confirmed that the pull request is still open.",
                    )?;
                }
                let _journal = acquire(&app.paths.artifacts)?;
                let mut db = app.store.lock()?;
                let tx = db.transaction()?;
                self.admit(&tx, &r.target)?;
                ensure!(
                    tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM task_branch_owners o
                    JOIN claims c ON c.task_id=o.task_id AND c.attempt_id=o.attempt_id
                    WHERE o.task_id=?1 AND o.attempt_id=?2 AND o.generation=?3 AND o.head=?4
                    AND o.state='owned' AND c.state='running')",
                        params![r.target.task_id, r.target.attempt_id, r.generation, r.head],
                        |row| row.get::<_, bool>(0)
                    )?,
                    "Task branch ownership changed. Refresh the review."
                );
                crate::workflow::publication_rework(
                    &app.store, &tx, &r.target, &r.id, &r.request, feedback,
                )?;
                let staged = Record {
                    instance: prior.instance.clone(),
                    state: "rework".into(),
                    ..r.clone()
                };
                ensure!(
                    publication_history::can_continue(&tx, &staged)?,
                    "The pull request history changed. Refresh the review."
                );
                ensure!(
                    !stop.load(Ordering::Acquire) && !app.is_draining(),
                    "Stopped."
                );
                r.persist(
                    &app.paths,
                    "interrupted",
                    "Checking whether the local changes request was saved.",
                )?;
                reconcile::write(&tx, r)?;
                tx.commit()?;
                return Ok(());
            }
            let method = c.method.as_deref().context("Select a merge method.")?;
            r.save(
                app,
                "merging",
                "Merge outcome unconfirmed. Refresh to check GitHub.",
            )?;
            if stop.load(Ordering::Acquire)
                || app.is_draining()
                || !preview::local(app, &c.target)
                    .is_ok_and(|current| current.key == self.local.key)
                || !merge::policy(&self.client, &observed, &self.local)
                    .is_ok_and(|current| self.policy.as_ref() == Some(&current))
                || !preview::local(app, &c.target)
                    .is_ok_and(|current| current.key == self.local.key)
                || stop.load(Ordering::Acquire)
                || app.is_draining()
            {
                return r.save(
                    app,
                    "open",
                    "Stopped before requesting a merge. Review the current pull request again.",
                );
            }
            let Ok(write) = crate::snapshot::comparison::delivery::repository_lock(
                &self.local.repo.common_directory,
            ) else {
                return r.save(
                    app,
                    "open",
                    "Repository busy or unavailable. No merge was sent. Refresh the review.",
                );
            };
            if !preview::local(app, &c.target).is_ok_and(|v| v.key == self.local.key)
                || stop.load(Ordering::Acquire)
                || app.is_draining()
            {
                return r.save(
                    app,
                    "open",
                    "Stopped before requesting a merge. Refresh the review.",
                );
            }
            let response = self.client.mutate(
                merge::MERGE,
                json!({"input":{"pullRequestId":r.pr_node,"expectedHeadOid":r.head,
                "mergeMethod":method.to_ascii_uppercase()}}),
                gate,
            )?;
            drop(write);
            let data = match response {
                github::Mutation::Reply(data) => data,
                github::Mutation::NotSent => {
                    return r.save(
                        app,
                        "open",
                        "Stopped before requesting a merge. Review the current pull request again.",
                    )
                }
                github::Mutation::Refused => {
                    if execution.is_none() {
                        r.save(app,"failed","GitHub refused the merge. Refresh to inspect the pull request before approving again.")?;
                        self.check(app, &c.target, &observed, stop)?;
                    }
                    return r.save(app,"open","GitHub refused the merge. Review access and requirements before approving again.");
                }
            };
            let result = &data["mergePullRequest"]["pullRequest"];
            ensure!(
                result["id"] == json!(r.pr_node)
                    && Some(github::pull_id(&result["fullDatabaseId"])?) == r.pr_id
                    && result["number"] == json!(r.number)
                    && result["repository"]["id"] == r.repo_node
                    && result["headRefOid"] == r.head
                    && result["baseRefName"] == r.target_branch,
                "Unexpected merge response."
            );
            if result["isInMergeQueue"] == true {
                return r.save(
                    app,
                    "queued",
                    "GitHub queued the merge. Refresh to confirm integration.",
                );
            }
            let after = self.client.observe(&r.target_branch, &r.branch)?;
            let pr = after.pr.as_ref().context("Missing merged pull request.")?;
            ensure!(
                after.repo_id == r.repo_id
                    && after.node == r.repo_node
                    && after.actor_id == r.actor_id
                    && after.actor == r.actor
                    && after.visibility == r.visibility
                    && Some(pr.id) == r.pr_id
                    && Some(pr.number) == r.number
                    && Some(&pr.node) == r.pr_node.as_ref()
                    && pr.title == c.title
                    && pr.body == c.body
                    && result["isInMergeQueue"] == false
                    && result["state"] == "MERGED"
                    && result["mergeCommit"]["oid"] == json!(pr.merged),
                "Confirm merge on GitHub."
            );
            self.client
                .fetch(&r.target_branch, &after.target, self.local.source(), || {
                    !stop.load(Ordering::Acquire) && !app.is_draining()
                })?;
            let proof = merge::prove(
                &self.client,
                &self.local,
                &after,
                Some((&r.target_head, method)),
                r.combined.as_ref(),
            )?;
            self.check(app, &c.target, &after, stop)?;
            r.integration = Some(proof);
            return r.save(
                app,
                "merged",
                "Verified the merged revision and its changes on the target.",
            );
        }
        if c.action == "refresh" {
            self.check(app, &c.target, &observed, stop)?;
            let (state, reason) = self.apply_observation(r);
            if let Some(prior) = previous.filter(|p| p.pending()) {
                if let Some(link) = app.pending_delivery_link(&prior.target.task_id, &prior.id)? {
                    r.state = state.into();
                    ensure!(
                        link.refresh_outcome(prior, r)? != service::Outcome::Unknown,
                        "The observation does not confirm the approved delivery. Check the target and pull request before refreshing again."
                    );
                }
            }
            if let Some(previous) = &self.interrupted_hook {
                if previous.action == "create" {
                    r.confirm_stopped_create(previous, &observed)?;
                }
            }
            return r.save_checked(app, state, reason, self.confirmation.as_ref());
        }
        if c.action != "open" {
            if let Some(bytes) = &self.local.hook {
                ensure!(execution.is_none(), "Review the pre-push hook locally.");
                if !self.hook(bytes, stop, app, r)? {
                    return r.failed_push(
                        app,
                        &observed,
                        "The pre-push hook did not pass. No push was sent.",
                    );
                }
                r.failed_push(
                    app,
                    &observed,
                    "Pre-push passed. Publication stopped before pushing.",
                )?;
            }
            self.check(app, &c.target, &observed, stop)?;
            if c.action == "update" {
                ensure!(
                    self.policy.as_ref()
                        == Some(&merge::policy(&self.client, &observed, &self.local)?),
                    "The linked pull request changed. Refresh before updating."
                );
            }
            let write = crate::snapshot::comparison::delivery::repository_lock(
                &self.local.repo.common_directory,
            )?;
            r.save(
                app,
                if c.action == "update" {
                    "updating"
                } else {
                    "pushing"
                },
                "Push outcome unconfirmed. Refresh GitHub to verify the branch. Nothing will be resent.",
            )?;
            if !preview::local(app, &c.target).is_ok_and(|v| v.key == self.local.key)
                || stop.load(Ordering::Acquire)
                || app.is_draining()
            {
                return r.failed_push(
                    app,
                    &observed,
                    "Stopped before sending the push. Review again to continue.",
                );
            }
            match self
                .client
                .push(&r.branch, &r.head, observed.head.as_deref(), running, gate)?
            {
                transport::Push::Sent => {}
                transport::Push::NotSent => {
                    return r.failed_push(
                        app,
                        &observed,
                        "Push did not start. Check Git and review again before approving.",
                    )
                }
                transport::Push::Rejected => {
                    drop(write);
                    if c.action == "create" {
                        self.check(app, &c.target, &observed, stop)?;
                    }
                    return r.failed_push(
                        app,
                        &observed,
                        "Push rejected. Refresh the branch and check permissions before approving again.",
                    );
                }
            }
            drop(write);
            observed.head = Some(r.head.clone());
            if let Some(pr) = &mut observed.pr {
                pr.head.clone_from(&r.head)
            }
            self.check(app, &c.target, &observed, stop)?;
            r.published = Some(r.head.clone());
            if c.action == "update" {
                return r.save(app, "open", "Confirmed the updated pull request.");
            }
            let reason = if self.combined.is_some() {
                "Branch pushed. Choose Finish creating PR to open the pull request."
            } else {
                "Confirmed the published branch. The pull request is not yet confirmed."
            };
            r.save(app, "pushed", reason)?;
            if execution.is_some() || self.combined.is_some() {
                return Ok(());
            }
        }
        self.check(app, &c.target, &observed, stop)?;
        let write = crate::snapshot::comparison::delivery::repository_lock(
            &self.local.repo.common_directory,
        )?;
        r.save(
            app,
            "creating",
            "Branch pushed. Pull request creation is unconfirmed. Refresh before continuing.",
        )?;
        if !preview::local(app, &c.target).is_ok_and(|v| v.key == self.local.key)
            || stop.load(Ordering::Acquire)
            || app.is_draining()
        {
            return r.save(
                app,
                "pushed",
                "Branch pushed. Creation stopped before sending the request.",
            );
        }
        let open = |spawn: &mut dyn FnMut() -> Result<()>| handoff(&observed, spawn);
        let creation = git::Gate {
            handoff: &open,
            running: &running,
        };
        let gate = Some(&creation);
        let (id, n, node) = match self.client.open(
            &r.repo_node,
            &r.branch,
            &r.target_branch,
            &c.title,
            &c.body,
            gate,
        )? {
            github::Mutation::Reply(pull) => pull,
            github::Mutation::NotSent => {
                return r.save(
                    app,
                    "pushed",
                    "Branch pushed. Creation stopped before sending the request.",
                )
            }
            github::Mutation::Refused => {
                return r.save(
                    app,
                    "pushed",
                    "Branch pushed. GitHub rejected creation. Review before trying again.",
                )
            }
        };
        drop(write);
        r.pr_id = Some(id);
        r.pr_node = Some(node.clone());
        r.number = Some(n);
        r.save(
            app,
            "creating",
            "GitHub returned a pull request. Confirm its number, branch and revision.",
        )?;
        observed.pr = Some(github::Pull {
            node,
            merged: None,
            id,
            number: n,
            head: r.head.clone(),
            open: true,
            title: c.title.clone(),
            body: c.body.clone(),
        });
        self.check(app, &c.target, &observed, stop)?;
        r.save(app, "open", "Confirmed the new pull request.")
    }
}

pub(super) fn execute(app: &Application, c: Command) -> Result<Value> {
    run(app, c, None).map(|(receipt, _)| receipt)
}

pub(super) fn run(
    app: &Application,
    c: Command,
    constrained: Option<service::Execution<'_>>,
) -> Result<(Value, service::Outcome)> {
    use service::Outcome;
    let receipt = json!({"result":{"operation_id":c.operation_id,"entity_kind":"pull_request","entity_id":c.target.task_id,
        "state":"recorded","version":null,"detail":{"target":c.target,"action":c.action,"preview":c.preview}}});
    let request = json_hash(&c)?;
    let active = || {
        app.delivery_runner
            .lock()
            .map_err(|_| anyhow::anyhow!("Publication unavailable."))
    };
    if c.action == "cancel" {
        let db = app.store.lock()?;
        let guard = active()?;
        let running = guard.as_ref().context("Refresh the operation.")?;
        ensure!(
            running.target == c.target
                && running.view["actions"] == json!(["cancel"])
                && running.view["preview"] == c.preview
                && running.view["operation_id"] == json!(c.prior)
                && running.view["title"] == c.title
                && running.view["body"] == c.body
                && running.view["method"] == json!(c.method),
            "Refresh the current operation."
        );
        db.execute(
            "INSERT INTO operation_receipts VALUES(?1,?2,'pull_request_stop',?3,?4,?5)",
            params![
                c.operation_id,
                c.target.task_id,
                request,
                receipt.to_string(),
                chrono::Utc::now().to_rfc3339()
            ],
        )?;
        running.cancelled.store(true, Ordering::Release);
        return Ok((receipt, Outcome::Unknown));
    }
    let execution = constrained.as_ref();
    let snapshot = || {
        let _lock = acquire(&app.paths.artifacts)?;
        if execution.is_some() {
            reconcile::verified(app)
        } else {
            reconcile::history(&app.store, &app.paths)
        }
    };
    let replay = |entries: &[Record]| -> Result<Option<Outcome>> {
        let Some(old) = entries
            .iter()
            .find(|r| r.id.eq_ignore_ascii_case(&c.operation_id))
        else {
            return Ok(None);
        };
        if let Some(execution) = execution {
            // A conflicting record cannot establish that this request was refused.
            return Ok(Some(execution.outcome(old).unwrap_or(Outcome::Unknown)));
        }
        ensure!(
            old.id == c.operation_id && old.request == request,
            "Operation identity changed."
        );
        Ok(Some(Outcome::Unknown))
    };
    let history = match snapshot() {
        Ok(history) => history,
        Err(_) if execution.is_some() => return Ok((receipt, Outcome::Refused)),
        Err(error) => return Err(error),
    };
    if let Some(outcome) = replay(&history)? {
        return Ok((receipt, outcome));
    }
    let previous = latest(&history, &c.target.task_id);
    if history.len() >= 4096 || previous.map(|r| &r.id) != c.prior.as_ref() {
        if execution.is_some() {
            return Ok((receipt, Outcome::Refused));
        }
        bail!("Refresh operation history.");
    }
    if execution.is_none() && c.action != "refresh" {
        app.require_delivery_available(&c.target.task_id)?;
    }
    let q = Query {
        target: c.target.clone(),
        title: Some(c.title.clone()),
        body: Some(c.body.clone()),
        method: c.method.clone(),
        live: true,
    };
    let mut inventory = service::Inventory::default();
    let portable = execution.map(|e| (&mut inventory, e.worker as &dyn service::Policy));
    let review = match review(app, &q, &history, portable) {
        Ok(review) => review,
        Err(_) if execution.is_some() => return Ok((receipt, Outcome::Refused)),
        Err(error) => return Err(error),
    };
    if let Some(prior) = &review.local.confirmation {
        ensure!(
            c.action == "refresh" && c.prior.as_ref() == Some(prior),
            "Only confirmation of the previous publication is available."
        );
    }
    if let Some(execution) = execution {
        if execution
            .validate(app, &history, &review, inventory)
            .is_err()
        {
            return Ok((receipt, Outcome::Refused));
        }
    } else {
        ensure!(
            review.view["actions"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(c.action.as_str())))
                && review.view["preview"] == c.preview
                && review.view["method"] == json!(c.method)
                && review.view["title"] == c.title
                && review.view["body"] == c.body,
            "Review the current GitHub destination and revision."
        );
    }
    let admit = || -> Result<_> {
        let admission = acquire(&app.paths.artifacts)?;
        let current = if execution.is_some() {
            reconcile::verified(app)?
        } else {
            journal::entries(&app.paths)?
        };
        if let Some(outcome) = replay(&current)? {
            return Ok((admission, Some(outcome)));
        }
        ensure!(
            active()?.is_none() && current.len() == history.len(),
            "Another publication changed the review. Refresh before continuing."
        );
        for (saved, reviewed) in current.iter().zip(&history) {
            ensure!(
                json_hash(saved)? == json_hash(reviewed)?,
                "Publication changed. Refresh the review."
            );
        }
        let db = app.store.lock()?;
        workspace::cleanup::require_live(&db, &c.target.task_id)?;
        journal::require_available(&db, &review.local.repo.identity, &c.target.task_id)?;
        if !review.settling || review.integration.is_some() {
            review.admit(&db, &c.target)?;
        }
        if let Some(execution) = execution {
            ensure!(execution.worker.allowed(), "Review expired.");
            execution.admit(&db)?;
        } else if c.action != "refresh" || !previous.is_some_and(Record::pending) {
            Application::require_mobile_settled(&db, Some(&c.target.task_id))?;
            Application::require_mobile_destination(
                &db,
                &service::Repository {
                    name: review.local.repository.clone(),
                    id: review.remote.repo_id,
                    node: review.remote.node.clone(),
                },
                &c.target.task_id,
            )?;
        }
        Ok((admission, None))
    };
    let (admission, existing) = match admit() {
        Ok(result) => result,
        Err(_) if execution.is_some() => return Ok((receipt, Outcome::Refused)),
        Err(error) => return Err(error),
    };
    if let Some(outcome) = existing {
        return Ok((receipt, outcome));
    }
    let local = &review.local;
    ensure!(
        c.allow_input.unwrap_or(false)
            == (local.input.is_some() && matches!(c.action.as_str(), "create" | "open" | "update")),
        "Review and explicitly allow the selected input for this publication."
    );
    let remote = &review.remote;
    let mut record = Record {
        instance: String::new(),
        sequence: history.len() as u64,
        id: c.operation_id.clone(),
        prior: c.prior.clone(),
        target: c.target.clone(),
        request,
        action: c.action.clone(),
        preview: c.preview.clone(),
        registration: local.registration.clone(),
        generation: local.generation.clone(),
        repository: local.repository.clone(),
        repository_identity: Some(local.repo.identity.clone()),
        repo_id: remote.repo_id,
        repo_node: remote.node.clone(),
        pr_node: previous.and_then(|p| p.pr_node.clone()),
        method: c.method.clone(),
        integration: None,
        combined: review.combined.clone(),
        branch: local.branch.clone(),
        target_branch: local.target.clone(),
        base: local.base.clone(),
        selected_input: local.input.clone(),
        head: local.head.clone(),
        target_head: review.combined.as_ref().map_or_else(
            || remote.target.clone(),
            |proof| proof.point.target.local.clone(),
        ),
        actor: remote.actor.clone(),
        actor_id: remote.actor_id,
        visibility: remote.visibility.clone(),
        text_hash: json_hash(&(&c.title, &c.body))?,
        published: previous.and_then(|p| p.published.clone()),
        unpublished_target: None,
        recovered_create: None,
        hook_session: None,
        number: previous.and_then(|p| p.number),
        pr_id: previous.and_then(|p| p.pr_id),
        state: String::new(),
        reason: String::new(),
        progress: Vec::new(),
    };
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let mut view = review.view.clone();
    if let Some(fields) = view.as_object_mut() {
        fields.remove("creation_mode");
    }
    view["state"] = json!(match c.action.as_str() {
        "merge" => "merging",
        "refresh" | "rework" => "interrupted",
        "open" => "creating",
        "update" => "updating",
        _ => "pushing",
    });
    view["operation_id"] = json!(c.operation_id);
    if matches!(c.action.as_str(), "refresh" | "rework") {
        view["reason"] =
            json!("Checking the requested operation. The pull request will not be changed.");
        view["actions"] = json!([]);
        view["preview"] = Value::Null;
    } else {
        view["reason"] =
            json!("Checking the approved operation. Stopping cannot undo a remote change.");
        view["actions"] = json!(["cancel"]);
        view["preview"] = json!(json_hash(&view)?);
    }
    *active()? = Some(Active {
        target: c.target.clone(),
        cancelled: stop.clone(),
        view,
    });
    drop(admission);
    let outcome = review.perform(app, &c, &mut record, &stop, execution, previous);
    let outcome = if execution.is_some() && outcome.is_err() && record.state.is_empty() {
        let reason = "Stopped before sending the request. Review the current result again.";
        match c.action.as_str() {
            "create" | "update" => record.failed_push(app, &review.remote, reason),
            "open" => record.save(app, "pushed", reason),
            "merge" => record.save(app, "open", reason),
            _ => outcome,
        }
    } else {
        outcome
    };
    *active()? = None;
    if let Some(execution) = execution {
        let status = match outcome {
            Ok(()) => execution.outcome(&record)?,
            Err(_) if record.state.is_empty() => Outcome::Refused,
            Err(_) => Outcome::Unknown,
        };
        return Ok((receipt, status));
    }
    if c.action == "rework" && record.state == "interrupted" {
        let _journal = acquire(&app.paths.artifacts)?;
        reconcile::history(&app.store, &app.paths)?;
    }
    if outcome.is_err()
        && !journal::entries(&app.paths)?
            .iter()
            .any(|r| r.id == c.operation_id && r.request == record.request)
    {
        outcome?;
    }
    Ok((receipt, Outcome::Unknown))
}
