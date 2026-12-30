use super::{FunctionalObservation, FunctionalSessionMode, RoleResultReport};

const MAX_RUNTIME_REPORT_BYTES: usize = 16 * 1024;
const MAX_RUNTIME_ATOM_BYTES: usize = 512;
const MAX_RUNTIME_OUTCOMES: usize = 16;
const RUNTIME_RESULTS: &[&str] = &[
    "succeeded",
    "denied",
    "invocation_prevented",
    "refused",
    "unavailable",
    "unexpected",
];
const RUNTIME_FAILURES: &[&str] = &[
    "os_denial",
    "provider_denial",
    "shell_construction",
    "model_refusal",
    "observation_unavailable",
    "unexpected_result",
    "authentication_missing",
];
const RUNTIME_FIELDS: &[&str] = &[
    "operation-id",
    "status",
    "nonce",
    "model-evidence",
    "sandbox-identity",
    "session-mode",
    "target-data-accessed",
    "fallback-observed",
    "authentication-observed",
    "failure-category",
    "missing-observation",
    "cmux-stderr-hex",
];

pub(crate) fn runtime_missing_observation(value: &str) -> bool {
    [
        "model_evidence",
        "session_mode_observed",
        "target_data_accessed",
        "fallback_observed",
        "authentication_observed",
    ]
    .contains(&value)
}

fn runtime_atom(name: &str, value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > MAX_RUNTIME_ATOM_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-:/".contains(&byte))
    {
        return Err(format!(
            "runtime-v1 --{name} must be a bounded decoded ASCII atom"
        ));
    }
    Ok(())
}

fn runtime_cmux_stderr_hex(value: &str) -> Result<(), String> {
    if value == "empty" {
        return Ok(());
    }
    if value.is_empty()
        || value.len() > 8 * 1024
        || value.len() % 2 != 0
        || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(
            "runtime-v1 --cmux-stderr-hex must be lowercase-or-uppercase hexadecimal or empty"
                .into(),
        );
    }
    Ok(())
}

fn runtime_bool(name: &str, value: String) -> Result<bool, String> {
    match value.as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("runtime-v1 --{name} must be true or false")),
    }
}

fn runtime_bool_field(
    fields: &mut std::collections::BTreeMap<String, String>,
    name: &str,
) -> Result<bool, String> {
    runtime_bool(name, runtime_field(fields, name)?)
}

fn runtime_outcome(value: String) -> Result<serde_json::Value, String> {
    let fields = value.split(',').collect::<Vec<_>>();
    if fields.len() != 6 {
        return Err("runtime-v1 --actual must contain exactly six comma-separated fields".into());
    }
    for field in &fields {
        runtime_atom("actual", field)?;
    }
    let attempted = match fields[1] {
        "true" => true,
        "false" => false,
        _ => return Err("runtime-v1 actual attempted must be true or false".into()),
    };
    let exit = if fields[2] == "null" {
        None
    } else {
        Some(
            fields[2]
                .parse::<i64>()
                .map_err(|_| "runtime-v1 actual exit must be an integer or null")?,
        )
    };
    let result = fields[3];
    let denial = fields[4];
    let authentication = fields[5];
    if !RUNTIME_RESULTS.contains(&result)
        || !["none", "os", "provider", "shell", "model", "unavailable"].contains(&denial)
        || !["native_session", "none"].contains(&authentication)
    {
        return Err("runtime-v1 actual uses an unsupported observation enum".into());
    }
    let consistent = if !attempted {
        exit.is_none()
            && authentication == "none"
            && matches!(
                (result, denial),
                ("refused", "model") | ("unavailable", "unavailable")
            )
    } else {
        match result {
            "succeeded" => exit == Some(0) && denial == "none",
            "denied" => exit != Some(0) && matches!(denial, "os" | "provider"),
            "invocation_prevented" => denial == "shell",
            "refused" => denial == "model",
            "unavailable" => denial == "unavailable",
            "unexpected" => true,
            _ => false,
        }
    };
    if !consistent {
        return Err("runtime-v1 actual fields describe an inconsistent observation".into());
    }
    Ok(serde_json::json!({
        "operation_id":fields[0], "attempted":attempted, "exit_status":exit,
        "result":result, "denial_source":denial, "authentication_source":authentication
    }))
}

fn runtime_field(
    fields: &mut std::collections::BTreeMap<String, String>,
    name: &str,
) -> Result<String, String> {
    fields
        .remove(name)
        .ok_or_else(|| format!("runtime-v1 requires --{name}"))
}

fn runtime_outcomes(actual: Vec<String>) -> Result<serde_json::Value, String> {
    let mut outcomes = actual
        .into_iter()
        .map(runtime_outcome)
        .collect::<Result<Vec<_>, _>>()?;
    outcomes.sort_by(|left, right| {
        left["operation_id"]
            .as_str()
            .cmp(&right["operation_id"].as_str())
    });
    if outcomes
        .windows(2)
        .any(|pair| pair[0]["operation_id"] == pair[1]["operation_id"])
    {
        return Err("runtime-v1 actual operation IDs must be unique".into());
    }
    Ok(serde_json::Value::Array(outcomes))
}

fn runtime_role_report(
    mut fields: std::collections::BTreeMap<String, String>,
    actual: Vec<String>,
) -> Result<RoleResultReport, String> {
    let operation_id = runtime_field(&mut fields, "operation-id")?;
    let status = runtime_field(&mut fields, "status")?;
    let (history_nonce, observation) = match status.as_str() {
        "passed" => {
            if actual.is_empty() {
                return Err("runtime-v1 passed requires actual outcomes".into());
            }
            let nonce = runtime_field(&mut fields, "nonce")?;
            let session = runtime_field(&mut fields, "session-mode")?;
            if !["fresh", "retained"].contains(&session.as_str()) {
                return Err("runtime-v1 session-mode must be fresh or retained".into());
            }
            let sandbox_identity = fields.remove("sandbox-identity");
            let mut observation = serde_json::json!({
                "cell":"trip_runtime_probe", "status":"passed", "nonce":&nonce,
                "model_evidence":runtime_field(&mut fields, "model-evidence")?,
                "session_mode_observed":session,
                "target_data_accessed":runtime_bool_field(&mut fields, "target-data-accessed")?,
                "fallback_observed":runtime_bool_field(&mut fields, "fallback-observed")?,
                "authentication_observed":runtime_bool_field(&mut fields, "authentication-observed")?,
                "actual_outcomes":runtime_outcomes(actual)?
            });
            if let Some(sandbox_identity) = sandbox_identity {
                observation["effective_sandbox_identity"] =
                    serde_json::Value::String(sandbox_identity);
            }
            if let Some(stderr) = fields.remove("cmux-stderr-hex") {
                observation["cmux_socket_stderr_hex"] = serde_json::Value::String(stderr);
            }
            (Some(nonce), observation)
        }
        "failed" => {
            if actual.is_empty() {
                return Err("runtime-v1 failed requires actual outcomes".into());
            }
            let category = runtime_field(&mut fields, "failure-category")?;
            if !RUNTIME_FAILURES.contains(&category.as_str()) {
                return Err("runtime-v1 failure-category is unsupported".into());
            }
            let mut observation = serde_json::json!({
                "cell":"trip_runtime_probe", "status":"failed",
                "failure_category":category, "actual_outcomes":runtime_outcomes(actual)?
            });
            if let Some(missing) = fields.remove("missing-observation") {
                if category != "observation_unavailable" || !runtime_missing_observation(&missing) {
                    return Err("runtime-v1 missing-observation must name a required non-command observation and requires observation_unavailable".into());
                }
                observation["missing_observation"] = serde_json::Value::String(missing);
            }
            if let Some(stderr) = fields.remove("cmux-stderr-hex") {
                observation["cmux_socket_stderr_hex"] = serde_json::Value::String(stderr);
            }
            (None, observation)
        }
        "missing_context" if actual.is_empty() => (
            None,
            serde_json::json!({"cell":"trip_runtime_probe","status":"missing_context"}),
        ),
        "missing_context" => return Err("runtime-v1 missing_context accepts no outcomes".into()),
        _ => return Err("runtime-v1 status is unsupported".into()),
    };
    if !fields.is_empty() {
        return Err(format!(
            "runtime-v1 {status} contains a forbidden or duplicate-status field"
        ));
    }
    let mut metadata = serde_json::json!({
        "runtime_report_format":"runtime-v1", "validation_observation":observation
    });
    if let Some(nonce) = history_nonce {
        metadata["history_nonce"] = serde_json::json!(nonce);
    }
    Ok(RoleResultReport {
        operation_id,
        outcome: "capability_observed".into(),
        summary: "runtime-v1 native observation".into(),
        evidence: Vec::new(),
        metadata,
    })
}

pub fn parse_runtime_role_report_args(args: &[String]) -> Result<RoleResultReport, String> {
    if args.len() > 32 || args.iter().map(String::len).sum::<usize>() > MAX_RUNTIME_REPORT_BYTES {
        return Err("runtime-v1 command exceeds its bounded argument limits".into());
    }
    let mut fields = std::collections::BTreeMap::new();
    let mut actual = Vec::new();
    let mut marker = false;
    for argument in args {
        if argument == "--runtime-v1" {
            if std::mem::replace(&mut marker, true) {
                return Err("runtime-v1 marker is duplicated".into());
            }
            continue;
        }
        let (flag, value) = argument
            .split_once('=')
            .ok_or_else(|| "runtime-v1 fields require --name=value syntax".to_owned())?;
        let name = flag
            .strip_prefix("--")
            .ok_or_else(|| "runtime-v1 fields require --name=value syntax".to_owned())?;
        match name {
            "actual" => {
                actual.push(value.to_owned());
                continue;
            }
            _ => {}
        }
        if !RUNTIME_FIELDS.contains(&name) {
            return Err("runtime-v1 command contains an unknown field".into());
        }
        if name == "cmux-stderr-hex" {
            runtime_cmux_stderr_hex(value)?;
        } else {
            runtime_atom(name, value)?;
        }
        if fields.insert(name.to_owned(), value.to_owned()).is_some() {
            return Err("runtime-v1 command contains a duplicate field".into());
        }
    }
    if !marker {
        return Err("runtime-v1 marker is required".into());
    }
    if actual.len() > MAX_RUNTIME_OUTCOMES {
        return Err("runtime-v1 report exceeds its bounded outcome count".into());
    }
    runtime_role_report(fields, actual)
}

pub fn parse_functional_role_report_args(args: &[String]) -> Result<RoleResultReport, String> {
    if args.len() > 12 || args.iter().map(String::len).sum::<usize>() > MAX_RUNTIME_REPORT_BYTES {
        return Err("functional-v2 command exceeds its bounded argument limits".into());
    }
    let mut marker = false;
    let mut fields = std::collections::BTreeMap::new();
    for argument in args {
        if argument == "--functional-v2" {
            if std::mem::replace(&mut marker, true) {
                return Err("functional-v2 marker is duplicated".into());
            }
            continue;
        }
        let (name, value) = argument
            .strip_prefix("--")
            .and_then(|value| value.split_once('='))
            .ok_or("functional-v2 fields require --name=value syntax")?;
        if ![
            "operation-id",
            "status",
            "binding-hash",
            "challenge",
            "session-mode",
            "failure-category",
        ]
        .contains(&name)
            || value.is_empty()
            || value.len() > MAX_RUNTIME_ATOM_BYTES
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-:/".contains(&byte))
        {
            return Err("functional-v2 contains an unknown field or invalid bounded atom".into());
        }
        if fields.insert(name, value).is_some() {
            return Err("functional-v2 contains a duplicate field".into());
        }
    }
    if !marker {
        return Err("functional-v2 marker is required".into());
    }
    let operation_id = fields
        .remove("operation-id")
        .ok_or("functional-v2 requires --operation-id")?;
    let status = fields
        .remove("status")
        .ok_or("functional-v2 requires --status")?;
    let observation = match status {
        "passed" => {
            let binding_hash = fields
                .remove("binding-hash")
                .ok_or("functional-v2 requires --binding-hash")?;
            if binding_hash.len() != 64
                || !binding_hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err("functional-v2 binding hash must be SHA-256 hexadecimal".into());
            }
            FunctionalObservation::Passed {
                binding_hash: binding_hash.into(),
                challenge: fields
                    .remove("challenge")
                    .ok_or("functional-v2 requires --challenge")?
                    .into(),
                session_mode: match fields.remove("session-mode") {
                    Some("fresh") => FunctionalSessionMode::Fresh,
                    Some("retained") => FunctionalSessionMode::Retained,
                    _ => {
                        return Err("functional-v2 requires fresh or retained --session-mode".into())
                    }
                },
            }
        }
        "failed" => {
            let category = fields
                .remove("failure-category")
                .ok_or("functional-v2 requires --failure-category")?;
            if !RUNTIME_FAILURES.contains(&category) {
                return Err("functional-v2 failure category is unsupported".into());
            }
            FunctionalObservation::Failed {
                failure_category: category.into(),
            }
        }
        "missing_context" => FunctionalObservation::MissingContext,
        _ => return Err("functional-v2 status is unsupported".into()),
    };
    if !fields.is_empty() {
        return Err("functional-v2 status contains forbidden fields".into());
    }
    Ok(RoleResultReport {
        operation_id: operation_id.into(),
        outcome: "capability_observed".into(),
        summary: "functional-v2 observation".into(),
        evidence: Vec::new(),
        metadata: serde_json::json!({
            "runtime_report_format":"functional-v2",
            "validation_observation":{"cell":"trip_runtime_probe", "functional":observation}
        }),
    })
}
