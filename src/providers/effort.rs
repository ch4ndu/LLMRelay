use super::{claude, codex, shared_effort, CapabilityIdentity, Provider, CODEX_TRIP_BRIDGE};

/// Project a *qualification* onto the other supported effort. Never use this
/// to build a launch. Every other field, including the executable, hook bytes,
/// role, permissions, account and installed compatibility contract, stays exact.
pub(crate) fn at_role_effort(
    identity: &CapabilityIdentity,
    effort: &str,
) -> Option<CapabilityIdentity> {
    let binding = identity.compatibility.as_ref()?;
    let policy = &identity.security_policy;
    if binding.synthetic_origin
        || binding.provider != identity.provider
        || binding.exact_version != identity.executable_version
        || policy.get("checkout_scope").is_some()
        || policy["qualification_contract"] != "functional-v2"
        || !shared_effort(identity.provider, &identity.model, &identity.effort)
        || !shared_effort(identity.provider, &identity.model, effort)
    {
        return None;
    }
    let mut projected = identity.clone();
    let args = &mut projected.effective_argv;
    match identity.provider {
        Provider::Claude => {
            if !claude::supports_opus_56(&identity.executable_version)
                || identity.profile_version() != claude::WRITER_VERSION_351
                || policy["native_sandbox"]["policy_revision"] != claude::ISOLATED_ROLE_POLICY
                || args.get(..4)? != ["--model", &identity.model, "--effort", &identity.effort]
                || args.iter().filter(|arg| *arg == "--effort").count() != 1
            {
                return None;
            }
            args[3] = effort.into();
        }
        Provider::Codex => {
            if !codex::is_structured_version(identity.profile_version())
                || policy["transport"] != codex::structured_writer::TRIP_TRANSPORT
                || args.get(..2)? != [CODEX_TRIP_BRIDGE, "--"]
                || args.get(4)? != &identity.role.to_string()
                || (identity.effort == "medium"
                    && (args.len() != 8 || args[7] != "--effort=medium"))
                || (identity.effort == "high" && args.len() != 7)
            {
                return None;
            }
            let server = projected.security_policy["server_arguments"].as_array_mut()?;
            let mut indices = server.iter().enumerate().filter_map(|(i, arg)| {
                arg.as_str()?
                    .starts_with("model_reasoning_effort=")
                    .then_some(i)
            });
            let index = indices.next()?;
            if indices.next().is_some()
                || index == 0
                || server[index - 1] != "--config"
                || server[index] != format!("model_reasoning_effort=\"{}\"", identity.effort)
            {
                return None;
            }
            server[index] = format!("model_reasoning_effort=\"{effort}\"").into();
            args.truncate(7);
            if effort == "medium" {
                args.push("--effort=medium".into());
            }
        }
        Provider::Agy => return None,
    }
    projected.effort = effort.into();
    Some(projected)
}
