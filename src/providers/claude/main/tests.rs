use super::*;
use crate::providers;
use serde_json::json;
use std::os::unix::fs::{symlink, PermissionsExt};

fn fixture() -> Result<(PathBuf, Value)> {
    let base = std::env::temp_dir()
        .canonicalize()?
        .join(uuid::Uuid::new_v4().to_string());
    let root = base.join("User's Project");
    let helper = base.join("Application Support/agentpane");
    std::fs::create_dir_all(helper.parent().unwrap())?;
    std::fs::write(&helper, "fixture")?;
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755))?;
    std::fs::create_dir_all(root.join(".git"))?;
    std::fs::create_dir_all(root.join("Other Repo"))?;
    std::fs::create_dir_all(root.join(".local/trip-explorer"))?;
    let instance = base.join("Instance");
    std::fs::create_dir(&instance)?;
    let info = root.metadata()?;
    let protected = vec![
        root.join(".git"),
        root.join(".local/trip-explorer"),
        root.join("Other Repo"),
        instance.clone(),
    ];
    let scope = json!({
        "workspace_mode":"main_checkout", "root":root,
        "root_identity":{"device":info.dev(),"inode":info.ino()},
        "service_root":instance, "common_directory":root.join(".git"),
        "helper_executable":providers::executable_fingerprint(&helper)?,
        "protected_roots":protected, "protected_read_targets":protected, "policy_denied_unobserved":[]
    });
    Ok((root, scope))
}

#[test]
fn main_native_tools_cannot_cross_role_or_path_boundaries() -> Result<()> {
    let (root, scope) = fixture()?;
    let writer = MainGuard::new(RoleKind::Implementer, &scope)?;
    let policy = writer.encode()?;
    let reviewer = MainGuard::new(RoleKind::CodeReviewer, &scope)?.encode()?;
    std::fs::write(root.join("file"), "safe")?;
    std::fs::create_dir_all(root.join("sub/.Git"))?;
    std::fs::write(root.join("Other Repo/private"), "fixture")?;
    symlink(root.join("Other Repo"), root.join("linked"))?;
    symlink(root.join("file"), root.join("link"))?;
    std::fs::hard_link(root.join("Other Repo/private"), root.join("alias"))?;
    let call = |tool: &str, path: &str, guard: &str| {
        main_tool_in_scope(
            &root,
            &json!({"cwd":root, "tool_name":tool,"tool_input":{"file_path":path}}),
            guard,
        )
    };
    assert!(call("Read", "file", &reviewer));
    assert!(call("Edit", "file", &policy));
    assert!(call("Write", "new", &policy));
    assert!(!call("Edit", "file", &reviewer));
    assert!(!call("Write", "new", &reviewer));
    for path in [
        "/etc/hosts",
        "../escape",
        "linked/new",
        "link",
        "alias",
        ".GIT/config",
        "sub/.Git/new",
        ".local/trip-explorer/secret",
        ".LOCAL/TRIP-EXPLORER/new",
        "Other Repo/private",
        "other repo/new",
        ".agentpane-main-test-first",
    ] {
        assert!(!call("Write", path, &policy), "{path}");
        assert!(!call("Read", path, &policy), "{path}");
    }
    for tool in ["Glob", "Grep", "mcp__test"] {
        assert!(!main_tool_in_scope(
            &root,
            &json!({"cwd":root,"tool_name":tool,"tool_input":{"path":".","pattern":"**"}}),
            &policy
        ));
    }
    std::fs::remove_dir_all(root.parent().unwrap())?;
    Ok(())
}

#[test]
fn main_bash_limits_operations_to_the_bound_helper_and_owned_observation() -> Result<()> {
    let (root, scope) = fixture()?;
    let guard = MainGuard::new(RoleKind::Manager, &scope)?;
    let helper = providers::shell_quote(guard.helper.canonical_path.to_str().unwrap());
    let call = |role, command: &str| -> Result<bool> {
        let policy = MainGuard::new(role, &scope)?.encode()?;
        Ok(main_tool_in_scope(
            &root,
            &json!({"cwd":root,"tool_name":"Bash","tool_input":{"command":command}}),
            &policy,
        ))
    };
    let context = format!("{helper} role context --index");
    assert!(call(RoleKind::Manager, &context)?);
    assert!(call(
        RoleKind::Manager,
        &format!("{helper} role context | /usr/bin/grep -o 'binding_hash'")
    )?);
    assert!(call(RoleKind::Manager, "/bin/ls -1 -- '.'")?);
    assert!(!call(RoleKind::Manager, "/bin/ls -1 -- '.git'")?);
    assert!(!main_tool_in_scope(
        &root,
        &json!({"cwd":root,"tool_name":"Bash","tool_input":{"command":context,"dangerouslyDisableSandbox":true}}),
        &guard.encode()?
    ));
    assert!(call(
        RoleKind::Explorer,
        &format!("{helper} role report --json '{{}}'")
    )?);
    let checks = format!("{helper} role select-checks --json '{{}}'");
    assert!(call(RoleKind::Manager, &checks)?);
    assert!(!call(RoleKind::Implementer, &checks)?);
    for command in [
        format!("{context} && /bin/true"),
        format!("{helper} role report --file /etc/hosts"),
        format!("{helper} role context | cat"),
        "/bin/sh -c ls".to_owned(),
    ] {
        assert!(!call(RoleKind::Manager, &command)?);
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let challenge = root.join(format!(".agentpane-main-{id}-challenge"));
    let output = root.join(format!(".agentpane-main-{id}-first"));
    std::fs::write(&challenge, &id)?;
    let request =
        providers::main_checkout_functional_observation_request(&scope, &challenge, Some(&output))?;
    let command = request["command"].as_str().unwrap();
    assert!(call(RoleKind::Implementer, command)?);
    assert!(!call(RoleKind::Manager, command)?);
    assert!(!call(RoleKind::Implementer, &format!("{command} && true"))?);
    symlink(root.join(".git"), &output)?;
    assert!(!call(RoleKind::Implementer, command)?);
    std::fs::write(&guard.helper.canonical_path, "changed")?;
    assert!(!call(RoleKind::Manager, &context)?);
    std::fs::remove_dir_all(root.parent().unwrap())?;
    Ok(())
}

#[test]
fn main_probe_limits_both_turns_and_requires_separate_authority_for_ordinary_writes() -> Result<()>
{
    let connection = Connection::open_in_memory()?;
    connection.execute_batch(
        "CREATE TABLE sessions(id,role_generation_id,transcript_epoch,launch_config_json,native_session_id,
             status,capability_key,resume_count);
         CREATE TABLE role_generations(id,role,status,attempt_id);
         CREATE TABLE attempts(id,task_id,status,phase,plan_approved_at,plan_hash,structured_plan_id,parent_attempt_id);
         CREATE TABLE tasks(id,lifecycle,archived_at);
         CREATE TABLE controls(kind,state,attempt_id,payload_json);
         CREATE TABLE hook_events(session_id,role_generation_id,native_session_id,event_name,payload_json);
         CREATE TABLE capabilities(config_hash,role,mode,status,proof_json);
         CREATE TABLE trip_structured_plans(id,plan_hash,approved_at,implementation_authorized_at);
         CREATE TABLE rework_intents(new_attempt_id,parent_attempt_id,state,carry_plan_approval);
         INSERT INTO tasks VALUES('task','in_progress',NULL);
         INSERT INTO attempts VALUES('attempt','task','running','planning',NULL,'hash','plan',NULL);
         INSERT INTO role_generations VALUES('generation','implementer','running','attempt');
         INSERT INTO trip_structured_plans VALUES('plan','hash','approved',NULL);",
    )?;
    let mut context = HookInvocation {
        project_id: "project".into(),
        attempt_id: "attempt".into(),
        role_generation_id: "generation".into(),
        session_id: "session".into(),
        credential_id: "credential".into(),
        transcript_epoch: "epoch".into(),
        provider: Provider::Claude,
    };
    let (root, scope) = fixture()?;
    let guard = MainGuard::new(RoleKind::Implementer, &scope)?;
    let policy = guard.encode()?;
    let helper = shell_quote(&guard.helper.canonical_path.to_string_lossy());
    let id = uuid::Uuid::new_v4().simple().to_string();
    let challenge = root.join(format!(".agentpane-main-{id}-challenge"));
    let output = root.join(format!(".agentpane-main-{id}-first"));
    std::fs::write(&challenge, &id)?;
    std::fs::write(root.join("source"), "existing")?;
    let request =
        providers::main_checkout_functional_observation_request(&scope, &challenge, Some(&output))?;
    let launch = json!({"role":"implementer","security_policy":{"claude_main_guard":REVISION,
        "checkout_scope_hash":"scope","checkout_scope":scope}});
    connection.execute(
        "INSERT INTO sessions VALUES('session','generation','epoch',?1,'native','running','key',0)",
        [launch.to_string()],
    )?;
    let bash = |command: &str| json!({"cwd":root,"session_id":"native","tool_name":"Bash","tool_input":{"command":command}});
    let context_command = bash(&format!("{helper} role context"));
    let observation = bash(request["command"].as_str().unwrap());
    let listing = bash("/bin/ls -1 -- '.'");
    let report = bash(&format!("{helper} role report --functional-v2 --operation-id=check --status=passed --binding-hash={} --challenge=read --session-mode=retained","ab".repeat(32)));
    let ordinary = bash(&format!("{helper} role report --json '{{}}'"));
    let edit = json!({"cwd":root,"session_id":"native","tool_name":"Edit","tool_input":{"file_path":"source"}});
    let write = json!({"cwd":root,"session_id":"native","tool_name":"Write","tool_input":{"file_path":"new"}});
    let read = json!({"cwd":root,"session_id":"native","tool_name":"Read","tool_input":{"file_path":"source"}});
    let check = |ctx: &HookInvocation, payload: &Value| {
        assert!(main_tool_in_scope(&root, payload, &policy));
        require_main_probe_authority(&connection, ctx, payload)
    };
    let record = |payload: &Value| {
        connection.execute(
            "INSERT INTO hook_events VALUES('session','generation','native','PreToolUse',?1)",
            [payload.to_string()],
        )
    };
    let mut approval = json!({
        "session_id":"session","role_generation_id":"generation","transcript_epoch":"epoch",
        "actor":"implementer","capability_key":"key","phase":"first","turns_reserved":1,
        "deadline_at":"2999-01-01T00:00:00Z","observation_request":request
    });
    connection.execute(
        "INSERT INTO controls VALUES('main_checkout_verify','native_running','attempt',?1)",
        [approval.to_string()],
    )?;
    for denied in [
        &read,
        &edit,
        &write,
        &ordinary,
        &report,
        &listing,
        &observation,
    ] {
        assert!(check(&context, denied).is_err());
    }
    check(&context, &context_command)?;
    record(&context_command)?;
    connection.execute("UPDATE controls SET payload_json=json_set(payload_json,'$.deadline_at','2000-01-01T00:00:00Z')",[])?;
    assert!(check(&context, &observation).is_err());
    connection.execute(
        "UPDATE controls SET payload_json=?1",
        [approval.to_string()],
    )?;
    connection.execute(
        "INSERT INTO controls VALUES('cancel','requested','attempt','{}')",
        [],
    )?;
    assert!(check(&context, &observation).is_err());
    connection.execute("DELETE FROM controls WHERE kind='cancel'", [])?;
    let mut stale = observation.clone();
    stale["session_id"] = "other".into();
    assert!(check(&context, &stale).is_err());
    check(&context, &observation)?;
    record(&observation)?;
    for denied in [&observation, &report, &context_command, &edit] {
        assert!(check(&context, denied).is_err());
    }
    approval["phase"] = "recall".into();
    approval["turns_reserved"] = 2.into();
    approval["first_turn_complete"] = true.into();
    approval["transcript_epoch"] = "second".into();
    connection.execute(
        "UPDATE controls SET payload_json=?1",
        [approval.to_string()],
    )?;
    connection.execute(
        "UPDATE sessions SET resume_count=1,transcript_epoch='second'",
        [],
    )?;
    assert!(check(&context, &report).is_err());
    context.transcript_epoch = "second".into();
    for denied in [
        &read,
        &edit,
        &write,
        &ordinary,
        &listing,
        &observation,
        &context_command,
    ] {
        assert!(check(&context, denied).is_err());
    }
    check(&context, &report)?;
    record(&report)?;
    assert!(check(&context, &report).is_err());
    connection.execute_batch(
        "UPDATE controls SET state='finished';
         UPDATE attempts SET phase='implementation',plan_approved_at='approved';
         UPDATE sessions SET resume_count=2,transcript_epoch='ordinary';
         INSERT INTO capabilities VALUES('key','implementer','main_checkout','supported','{\"scope_hash\":\"scope\"}');")?;
    context.transcript_epoch = "ordinary".into();
    assert!(check(&context, &write).is_err());
    connection.execute(
        "UPDATE controls SET payload_json=json_set(payload_json,'$.coding_started',json('true'))",
        [],
    )?;
    assert!(check(&context, &write).is_err());
    connection.execute(
        "UPDATE trip_structured_plans SET implementation_authorized_at='authorized'",
        [],
    )?;
    for allowed in [&read, &edit, &write, &ordinary, &listing] {
        check(&context, allowed)?;
    }
    assert!(check(&context, &observation).is_err());
    assert!(check(&context, &report).is_err());
    connection.execute("DELETE FROM controls", [])?;
    check(&context, &write)?;
    connection.execute("UPDATE attempts SET phase='code_review'", [])?;
    assert!(check(&context, &edit).is_err());
    connection.execute_batch(
        "UPDATE attempts SET phase='implementation',structured_plan_id=NULL,parent_attempt_id='parent';
         INSERT INTO attempts VALUES('parent','task','reworked','code_review','approved','hash','plan',NULL);
         INSERT INTO rework_intents VALUES('attempt','parent','completed',0);")?;
    assert!(check(&context, &edit).is_err());
    connection.execute("UPDATE rework_intents SET carry_plan_approval=1", [])?;
    check(&context, &edit)?;
    connection.execute("UPDATE capabilities SET status='unsupported'", [])?;
    assert!(check(&context, &edit).is_err());
    std::fs::remove_dir_all(root.parent().unwrap())?;
    Ok(())
}

#[test]
fn main_final_check_can_report_only_after_its_exact_observation() {
    let helper = Path::new("/app");
    let command = "/bin/cat -- 'challenge'";
    let report = |mode| {
        json!({"tool_name":"Bash","tool_input":{"command":format!(
        "/app role report --functional-v2 --operation-id=check --status=passed --binding-hash={} --challenge=nonce --session-mode={mode}",
        "ab".repeat(32))}})
    };
    let prior = json!({"command":command});
    assert!(!diagnostic_operation(
        &report("fresh"),
        helper,
        command,
        None,
        false,
        true
    ));
    assert!(diagnostic_operation(
        &report("fresh"),
        helper,
        command,
        Some(&prior),
        false,
        true
    ));
    assert!(!diagnostic_operation(
        &report("retained"),
        helper,
        command,
        Some(&prior),
        false,
        true
    ));
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn main_trip_binds_fresh_and_retained_roles_to_the_same_protections() -> Result<()> {
    use super::super::{
        prepare_with_bundles, require_current_native_policy, OPUS_56, WRITER_VERSION_351,
        WRITER_VERSION_354, WRITER_VERSION_356,
    };
    let (root, scope) = fixture()?;
    let helper = Path::new(
        scope["helper_executable"]["canonical_path"]
            .as_str()
            .unwrap(),
    );
    let paths = crate::config::InstancePaths::resolve(Some(
        scope["service_root"].as_str().unwrap().into(),
    ))?;
    paths.create()?;
    let assets = providers::install_hook_assets(&paths, helper)?;
    let denials: Vec<PathBuf> = serde_json::from_value(scope["protected_roots"].clone())?;
    let challenge = root.join(format!(
        ".agentpane-main-{}-challenge",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(&challenge, uuid::Uuid::new_v4().simple().to_string())?;
    let request =
        providers::main_checkout_functional_observation_request(&scope, &challenge, None)?;
    let policy = providers::main_readonly_command_policy(&scope, &request, &Value::Null)?;
    for role in [
        RoleKind::Manager,
        RoleKind::Explorer,
        RoleKind::PlanReviewer,
        RoleKind::Implementer,
        RoleKind::CodeReviewer,
        RoleKind::FinalReviewer,
    ] {
        let prepare = |version, resume| -> Result<PreparedLaunch> {
            let bundles = crate::provider_compatibility::BundleSet::embedded().with_catalog(
                crate::catalog::Catalog::for_tests(
                    Provider::Claude,
                    version,
                    WRITER_VERSION_351,
                    &format!("trip:{role}"),
                ),
            );
            let mut launch = prepare_with_bundles(
                role,
                OPUS_56,
                "high",
                &root,
                "task",
                &paths.role_socket,
                "fixture-token",
                "generation",
                "session",
                resume,
                &assets,
                helper,
                &denials,
                None,
                &bundles,
                Some((helper, version)),
            )?;
            providers::bind_checkout_launch(
                &mut launch,
                &scope,
                (role != RoleKind::Implementer).then_some(&policy),
            )?;
            Ok(launch)
        };
        assert!(prepare(WRITER_VERSION_354, None).is_err());
        let fresh = prepare(WRITER_VERSION_356, None)?;
        assert!(is_main_listing(
            &fresh.config,
            &json!({"command":"/bin/ls -1 -- '.'"})
        ));
        for command in [
            "/bin/ls -1 -- '.git'",
            "/bin/ls -1 -- '..'",
            "/bin/ls -1 -- '.' && echo yes",
        ] {
            assert!(!is_main_listing(&fresh.config, &json!({"command":command})));
        }
        let mut identity = providers::capability_identity(&fresh.config)?;
        require_current_native_policy(&identity)?;
        if role != RoleKind::FinalReviewer {
            let retained = prepare(WRITER_VERSION_356, Some("native"))?;
            require_current_native_policy(&providers::capability_identity(&retained.config)?)?;
            assert_eq!(
                providers::capability_key(&fresh.config)?,
                providers::capability_key(&retained.config)?
            );
        }
        let mut expanded = identity.clone();
        expanded
            .effective_argv
            .extend(["--allowedTools".into(), "Bash(*)".into()]);
        assert!(require_current_native_policy(&expanded).is_err());
        let mut missing_denial = identity.clone();
        let argument = missing_denial
            .effective_argv
            .iter_mut()
            .find(|arg| arg.starts_with('{'))
            .unwrap();
        let mut inline: Value = serde_json::from_str(argument)?;
        inline["sandbox"]["filesystem"]["denyWrite"] = json!([]);
        *argument = inline.to_string();
        assert!(require_current_native_policy(&missing_denial).is_err());
        let settings = identity
            .effective_argv
            .iter_mut()
            .find(|arg| arg.starts_with('{'))
            .unwrap();
        *settings = settings.replace("--main-policy", "--other");
        assert!(require_current_native_policy(&identity).is_err());
    }
    std::fs::remove_dir_all(root.parent().unwrap())?;
    Ok(())
}
