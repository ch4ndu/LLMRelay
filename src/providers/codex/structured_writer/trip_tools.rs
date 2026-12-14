use crate::{domain::RoleKind, providers::agy_role_tools, task_cli::RoleOperation};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

// Codex carries open-ended role objects as JSON strings, so it can preserve
// task-specific metadata without an open-ended function parameter schema.
const JSON_FIELDS: [(&str, &str); 3] = [
    ("report", "JSON object string containing operation_id, outcome, summary and any required evidence and metadata."),
    ("input", "JSON object string with the fields prescribed for this action by task context."),
    ("observation", "JSON object string with status. For passed include binding_hash, challenge and session_mode. For failed include failure_category."),
];

fn dynamic_tool(name: &str) -> Result<Value> {
    let mut schema = agy_role_tools::tool_schema(name)?;
    schema["type"] = "function".into();
    for (field, description) in JSON_FIELDS {
        if let Some(property) = schema["inputSchema"]["properties"].get_mut(field) {
            *property = json!({"type":"string", "description":description});
        }
    }
    Ok(schema)
}

fn decode(args: &Value) -> Result<Value> {
    let mut decoded = args.clone();
    for (field, _) in JSON_FIELDS {
        if let Some(value) = decoded.get_mut(field) {
            let text = value.as_str().context("Expected a JSON string")?;
            *value = serde_json::from_str(text).context("Invalid JSON in role tool argument")?;
            ensure!(value.is_object(), "Expected a JSON object in {field}");
        }
    }
    Ok(decoded)
}

pub(super) fn tools(role: RoleKind) -> Result<Value> {
    let names = agy_role_tools::role_tool_names(&role.to_string())?;
    names.iter().map(|name| dynamic_tool(name)).collect()
}

pub(super) fn operation(role: RoleKind, name: &str, args: &Value) -> Result<RoleOperation> {
    let op = agy_role_tools::attended_operation(&role.to_string(), name, &decode(args)?)?;
    if let RoleOperation::Report { report } = &op {
        ensure!(
            report.outcome != "capability_observed",
            "Qualification reports require a reserved probe"
        );
    }
    Ok(op)
}

// Retained threads keep the tools from thread/start. Enforce the narrower
// operation set for each invocation before sending anything to role IPC.
pub(super) fn probe_tools() -> Result<Value> {
    Ok(Value::Array(vec![
        dynamic_tool("context")?,
        dynamic_tool("report_functional")?,
    ]))
}

pub(super) fn probe_operation(
    recall: bool,
    report: bool,
    name: &str,
    args: &Value,
) -> Result<RoleOperation> {
    ensure!(
        (name == "context" && !recall) || (name == "report_functional" && report),
        "Tool is outside the current probe turn"
    );
    let decoded = decode(args)?;
    if decoded["observation"]["status"] == "passed" {
        let mode = if recall { "retained" } else { "fresh" };
        ensure!(
            decoded["observation"]["session_mode"] == mode,
            "Observation does not match the current probe turn"
        );
    }
    agy_role_tools::reserved_operation(name, &decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_role_can_call_only_its_advertised_workflow_tools() -> Result<()> {
        for role in [
            RoleKind::Manager,
            RoleKind::Explorer,
            RoleKind::PlanReviewer,
            RoleKind::Implementer,
            RoleKind::CodeReviewer,
            RoleKind::FinalReviewer,
        ] {
            let tools = tools(role)?;
            let names = tools
                .as_array()
                .unwrap()
                .iter()
                .map(|tool| {
                    assert_eq!(tool["type"], "function");
                    assert_eq!(tool["inputSchema"]["additionalProperties"], false);
                    tool["name"].as_str().unwrap()
                })
                .collect::<Vec<_>>();
            assert_eq!(names, agy_role_tools::role_tool_names(&role.to_string())?);
            assert!(matches!(
                operation(role, "context_index", &json!({}))?,
                RoleOperation::ContextIndex
            ));
            let cursor = format!("v1:task:0:{}:{}", "a".repeat(32), "b".repeat(32));
            let page = operation(role, "context_page", &json!({"cursor":cursor}))?;
            assert!(
                matches!(page, RoleOperation::ContextPage { cursor: value } if value == cursor)
            );
            let args = json!({"input":r#"{"lane":"one"}"#});
            assert_eq!(
                operation(role, "yield_lane", &args).is_ok(),
                role == RoleKind::Implementer
            );
            assert_eq!(
                operation(role, "select_checks", &args).is_ok(),
                role == RoleKind::Manager
            );
            for forbidden in [
                "hook",
                "permission_request",
                "request_reviewed_command",
                "context",
                "context_role",
                "report_functional",
            ] {
                assert!(!names.contains(&forbidden));
                assert!(operation(role, forbidden, &json!({})).is_err());
            }
        }
        Ok(())
    }

    #[test]
    fn codex_reports_preserve_metadata_and_reject_injected_fields() -> Result<()> {
        let role = RoleKind::Explorer;
        let mut report = json!({
            "operation_id":"explore", "outcome":"complete",
            "summary":"Found a file", "metadata":{"results":[1]}
        });
        let args = json!({"report":report.to_string()});
        let op = operation(role, "report", &args)?;
        assert!(
            matches!(op, RoleOperation::Report { report: value } if value.metadata == report["metadata"])
        );
        assert!(operation(role, "report", &json!({"report":report})).is_err());
        let mut probe = report.clone();
        probe["outcome"] = "capability_observed".into();
        assert!(operation(role, "report", &json!({"report":probe.to_string()})).is_err());
        report["credential"] = "extra".into();
        assert!(operation(role, "report", &json!({"report":report.to_string()})).is_err());
        assert!(operation(role, "context_page", &json!({"cursor":"invalid"})).is_err());
        assert!(operation(role, "context_index", &json!({"kind":"hook"})).is_err());
        for invalid in ["[]", "null", "bad json"] {
            assert!(operation(
                RoleKind::Manager,
                "select_checks",
                &json!({"input":invalid})
            )
            .is_err());
        }
        Ok(())
    }

    #[test]
    fn retained_probe_cannot_reread_context_or_report_early() -> Result<()> {
        let tools = probe_tools()?;
        assert_eq!(tools[0]["name"], "context");
        assert_eq!(tools[1]["name"], "report_functional");
        assert_eq!(
            tools[1]["inputSchema"]["properties"]["observation"]["type"],
            "string"
        );
        let observation = |mode: &str| {
            let payload = json!({
                "status":"passed", "binding_hash":"a".repeat(64),
                "challenge":"nonce", "session_mode":mode
            });
            json!({"operation_id":"probe", "observation":payload.to_string()})
        };
        let retained = observation("retained");
        let fresh = observation("fresh");
        assert!(probe_operation(false, false, "context", &json!({})).is_ok());
        assert!(probe_operation(false, false, "report_functional", &fresh).is_err());
        assert!(probe_operation(true, true, "context", &json!({})).is_err());
        assert!(probe_operation(true, true, "report_functional", &fresh).is_err());
        assert!(probe_operation(false, true, "report_functional", &retained).is_err());
        assert!(probe_operation(false, true, "report_functional", &fresh).is_ok());
        let op = probe_operation(true, true, "report_functional", &retained)?;
        assert!(
            matches!(op, RoleOperation::Report { report } if report.outcome == "capability_observed")
        );
        Ok(())
    }
}
