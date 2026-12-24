use super::*;
use crate::mobile::{
    companion::Target,
    companion_tests::{call, intent},
    receipts,
    tests::scope,
};
use crate::server::web_operation_tests::server_test_application;

fn plan(step: Step) -> Plan {
    Plan {
        step,
        repo: "team/sample".into(),
        repository: "repo-ID".into(),
        branch: "agentpane/task".into(),
        target: "main".into(),
        base: "a".repeat(40),
        head: "b".repeat(40),
        tree: "c".repeat(40),
        pull: "pull-ID".into(),
        number: 8,
        account: "developer".into(),
        source: "d".repeat(64),
        proof: "e".repeat(64),
    }
}

#[test]
fn only_canonical_github_origins_and_closed_requests() -> Result<()> {
    for origin in [
        "https://github.com/team/sample.git",
        "git@github.com:team/sample",
    ] {
        assert_eq!(publication::repository(origin)?, "team/sample");
    }
    for origin in [
        "https://user@github.com/team/sample",
        "https://github.com/team/sample?x",
        "git@github.com:team/../sample",
        "https://github.com/team/a%2Fb",
        "https://github.com.evil/team/sample",
    ] {
        assert!(publication::repository(origin).is_err());
    }
    assert!(
        serde_json::from_value::<Request>(json!({"kind":"preview","repo":"other/project"}))
            .is_err()
    );
    Ok(())
}

#[test]
fn publish_cannot_merge_or_read_without_review() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut scope = scope();
    scope.config.features.push(Feature::Publish);
    let key = intent(
        &scope,
        Feature::Publish,
        Target::Task {
            task: "task".into(),
        },
    )?;
    let request = || Request::Confirm {
        step: Step::Merge,
        source: "a".repeat(64),
        proof: "b".repeat(64),
    };
    let error = handle(&call(&app, &scope, &key), request()).unwrap_err();
    assert_eq!(
        error.downcast_ref::<Failure>(),
        Some(&Failure::Unauthorized)
    );
    scope
        .config
        .features
        .extend([Feature::Review, Feature::Merge]);
    let error = handle(&call(&app, &scope, &key), request()).unwrap_err();
    assert_eq!(error.downcast_ref::<Failure>(), Some(&Failure::Invalid));
    assert!(key.existing(&app, &scope)?.is_none());
    let db = app.store.lock()?;
    let rejection = publication::source(&db, "project", "task")
        .err()
        .context("Unaccepted task was admitted")?;
    assert!(matches!(
        rejection.downcast_ref::<rusqlite::Error>(),
        Some(rusqlite::Error::QueryReturnedNoRows)
    ));
    drop(db);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn merge_requires_exact_head_tree_and_all_checks() {
    let plan = plan(Step::Merge);
    let mut r = json!({"id":plan.repository,"nameWithOwner":plan.repo,"mergeCommitAllowed":true,"viewerPermission":"WRITE",
        "ref":{"name":plan.branch,"target":{"oid":plan.head,"tree":{"oid":plan.tree},
            "parents":{"totalCount":1,"nodes":[{"oid":plan.base}]},"message":headline(&plan.branch)}}});
    let mut pr = json!({"number":8,"id":plan.pull,"url":"https://github.com/team/sample/pull/8",
        "title":headline(&plan.branch),"isCrossRepository":false,"headRepository":{"id":plan.repository},
        "baseRepository":{"id":plan.repository},"headRefName":plan.branch,"baseRefName":"main",
        "headRefOid":plan.head,"commits":{"totalCount":1,"nodes":[{"commit":{"oid":plan.head,
            "tree":{"oid":plan.tree},"message":headline(&plan.branch),"parents":{"totalCount":1,"nodes":[{"oid":plan.base}]},
            "statusCheckRollup":{"state":"SUCCESS","contexts":{"totalCount":1,
                "nodes":[{"id":"check","status":"COMPLETED","conclusion":"SUCCESS"}]}}}}]},
        "state":"OPEN","merged":false,"isDraft":false,"autoMergeRequest":null,
        "reviewDecision":"APPROVED","mergeable":"MERGEABLE","mergeStateStatus":"CLEAN"});
    assert!(plan.commit_matches(&r) && plan.pull_matches(&pr) && mergeable(&r, &pr));
    let (_, input) = plan.mutation(&r, &Content::default());
    assert_eq!(input["expectedHeadOid"], plan.head);
    pr["mergeable"] = json!("CONFLICTING");
    assert!(!mergeable(&r, &pr));
    pr["mergeable"] = json!("MERGEABLE");
    pr["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["totalCount"] = json!(2);
    assert!(!mergeable(&r, &pr));
    pr["headRefOid"] = json!("f".repeat(40));
    assert!(!plan.pull_matches(&pr));
    r["ref"]["target"]["tree"]["oid"] = json!("f".repeat(40));
    assert!(!plan.commit_matches(&r));
}

#[test]
fn uncertain_delivery_blocks_other_grants_until_exact_readback() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut scope = scope();
    scope
        .config
        .features
        .extend([Feature::Publish, Feature::Review]);
    let key = intent(
        &scope,
        Feature::Publish,
        Target::Task {
            task: "task".into(),
        },
    )?;
    let plan = plan(Step::Branch);
    let marker = json!({"repo":plan.repo,"branch":plan.branch,"plan":plan,"step":"branch","boot":"earlier","proof":plan.proof});
    let result = json!({"operation_id":key.id,"entity_id":key.id,"entity_kind":"mobile_job","state":"mobile_pending",
        "detail":{"mobile":{"key":key.key,"actor":key.actor,"marker":marker}}});
    app.store.lock()?.execute("INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
        VALUES(?1,?2,?3,?4,?5,'earlier')",rusqlite::params![key.id,key.actor,receipts::KIND,key.hash,result.to_string()])?;
    assert_eq!(readback(&app, None)?[0]["state"], "unknown");
    assert_eq!(key.existing(&app, &scope)?.unwrap()["state"], "UNCERTAIN");
    let other = json!({"repo":"TEAM/Sample"});
    let mut remote = json!({"id":plan.repository,"nameWithOwner":plan.repo,"ref":{"name":plan.branch,"target":{"oid":plan.head}}});
    assert!(admin::settle(&app, &key.id, &plan, &remote).is_err());
    assert!(admin::reserve(&*app.store.lock()?, &other).is_err());
    remote["ref"]["target"]["oid"] = json!(plan.base);
    admin::settle(&app, &key.id, &plan, &remote)?;
    assert_eq!(key.existing(&app, &scope)?.unwrap()["state"], "APPLIED");
    admin::reserve(&*app.store.lock()?, &other)?;
    assert!(!admin::available(&*app.store.lock()?, &plan)?);
    std::fs::remove_dir_all(root)?;
    Ok(())
}
