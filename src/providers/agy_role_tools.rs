use crate::domain::RoleKind;
use crate::task_cli::{self, RoleContextCursor, RoleOperation, RoleRequest};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::path::Path;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const FRAME_LIMIT: usize = 1024 * 1024;

/// The credential and peer checks in task_cli remain authoritative. Advertise
/// only operations relevant to the selected workflow role to the native agent.
pub(crate) fn role_tool_names(role: &str) -> Result<Vec<String>> {
    if role == "single_agent" {
        return Ok(vec!["context".into(), "report".into()]);
    }
    let kind = role.parse::<RoleKind>().map_err(anyhow::Error::msg)?;
    let mut names = vec!["context_index", "context_page", "report"];
    match kind {
        RoleKind::Manager => names.extend([
            "propose_transition",
            "acknowledge_guidance",
            "setup_read",
            "record_explorer_decision",
            "configure_lanes",
            "request_integration",
            "select_checks",
            "submit_conformance",
        ]),
        RoleKind::Implementer => names.push("yield_lane"),
        RoleKind::Explorer
        | RoleKind::PlanReviewer
        | RoleKind::CodeReviewer
        | RoleKind::FinalReviewer => {}
    }
    Ok(names.into_iter().map(String::from).collect())
}

struct Tool {
    name: &'static str,
    description: &'static str,
    fields: &'static [(&'static str, &'static str)],
}

impl Tool {
    fn schema(&self) -> Value {
        let mut properties = Map::new();
        for &(field, kind) in self.fields {
            let property = match (field, kind) {
                ("report", _) => json!({
                    "type":"object", "required":["operation_id","outcome","summary"],
                    "properties":{
                        "operation_id":{"type":"string","minLength":1,"description":"Unique ID for this report. Reuse only for an identical retry."},
                        "outcome":{"type":"string","minLength":1,"description":"Outcome allowed by the current task and role."},
                        "summary":{"type":"string","minLength":1},
                        "evidence":{"type":"array","maxItems":128,"items":{"type":"string"}},
                        "metadata":{"type":"object","description":"Include the fields required by the current task and outcome."}
                    },
                    "additionalProperties":false
                }),
                ("observation", _) => json!({
                    "type":"object", "required":["status"],
                    "properties":{
                        "status":{"type":"string","enum":["passed","failed","missing_context"]},
                        "binding_hash":{"type":"string","description":"Required for passed."},
                        "challenge":{"type":"string","description":"Required for passed."},
                        "session_mode":{"type":"string","enum":["fresh","retained"],"description":"Required for passed."},
                        "failure_category":{"type":"string","description":"Required for failed."}
                    }, "additionalProperties":false
                }),
                (_, "array") => json!({"type":"array","items":{"type":"string"}}),
                _ => json!({"type":kind}),
            };
            properties.insert(field.into(), property);
        }
        json!({"name":self.name, "description":self.description,
            "inputSchema":{"type":"object","required":self.fields.iter().map(|f| f.0).collect::<Vec<_>>(),
            "properties":properties, "additionalProperties":false}})
    }

    fn operation(&self, arguments: &Value) -> Result<RoleOperation> {
        let args = arguments
            .as_object()
            .context("Expected a tool arguments object")?;
        ensure!(
            args.len() == self.fields.len()
                && self.fields.iter().all(|(k, _)| args.contains_key(*k)),
            "Unexpected or missing role tool argument"
        );
        if self.name == "report_functional" {
            let observation = args["observation"]
                .as_object()
                .context("Expected a qualification observation")?;
            let operation_id = args["operation_id"]
                .as_str()
                .context("Expected an operation ID")?;
            let mut fields = vec![
                "--functional-v2".to_owned(),
                format!("--operation-id={operation_id}"),
            ];
            for (name, value) in observation {
                ensure!(
                    matches!(
                        name.as_str(),
                        "status"
                            | "binding_hash"
                            | "challenge"
                            | "session_mode"
                            | "failure_category"
                    ),
                    "Unknown qualification observation field"
                );
                let value = value.as_str().context("Expected a qualification string")?;
                fields.push(format!("--{}={value}", name.replace('_', "-")));
            }
            let report = crate::domain::parse_functional_role_report_args(&fields)
                .map_err(anyhow::Error::msg)?;
            return Ok(RoleOperation::Report { report });
        }
        // Several workflow operations preserve a JSON payload until role IPC
        // checks its task-specific schema. Match their advertised object type here.
        if let Some(input) = args.get("input") {
            ensure!(input.is_object(), "Expected a role input object");
        }
        if let Some(report) = args.get("report") {
            let report = report
                .as_object()
                .context("Expected a role report object")?;
            ensure!(
                report.keys().all(|key| matches!(
                    key.as_str(),
                    "operation_id" | "outcome" | "summary" | "evidence" | "metadata"
                )),
                "Unexpected role report field"
            );
        }
        let mut fields = args.clone();
        fields.insert("kind".into(), self.name.into());
        let operation: RoleOperation = serde_json::from_value(Value::Object(fields))?;
        if let RoleOperation::ContextPage { cursor } = &operation {
            RoleContextCursor::parse(cursor)?;
        }
        Ok(operation)
    }
}

// Hook and native permission events must originate from the provider. Model tools
// can submit only the existing task-scoped operations, checked again by role IPC.
const TOOLS: &[Tool] = &[
    Tool {
        name: "context_index",
        description: "Start reading the current task. Follow every index page and all listed section cursors using context_page before reporting.",
        fields: &[],
    },
    Tool {
        name: "context_page",
        description: "Read one page using the exact returned cursor. Reassemble each section's utf8_json_chunk values in order. Restart at context_index if a cursor is stale.",
        fields: &[("cursor", "string")],
    },
    Tool {
        name: "context",
        description: "Read bounded context for Single agent or a prescribed qualification.",
        fields: &[],
    },
    Tool {
        name: "report",
        description: "Submit the structured role report prescribed in task context.",
        fields: &[("report", "object")],
    },
    Tool {
        name: "report_functional",
        description: "Submit the prescribed functional-v2 observation for a qualification run.",
        fields: &[("operation_id", "string"), ("observation", "object")],
    },
    Tool {
        name: "propose_transition",
        description: "Propose a workflow phase with supporting evidence.",
        fields: &[
            ("operation_id", "string"),
            ("phase", "string"),
            ("evidence", "array"),
        ],
    },
    Tool {
        name: "acknowledge_guidance",
        description: "Acknowledge guidance delivered to this role.",
        fields: &[("guidance_id", "string")],
    },
    Tool {
        name: "setup_read",
        description: "Read an authorized setup file.",
        fields: &[("relative_path", "string")],
    },
    Tool {
        name: "record_explorer_decision",
        description: "Record whether to dispatch an Explorer.",
        fields: &[("input", "object")],
    },
    Tool {
        name: "configure_lanes",
        description: "Submit the reviewed implementation lanes.",
        fields: &[("input", "object")],
    },
    Tool {
        name: "request_integration",
        description: "Request integration of reviewed work.",
        fields: &[("input", "object")],
    },
    Tool {
        name: "yield_lane",
        description: "Yield the current implementation lane.",
        fields: &[("input", "object")],
    },
    Tool {
        name: "select_checks",
        description: "Select verification checks for the task.",
        fields: &[("input", "object")],
    },
    Tool {
        name: "submit_conformance",
        description: "Submit manager conformance evidence.",
        fields: &[("input", "object")],
    },
];

pub(crate) fn attended_operation(
    role: &str,
    name: &str,
    arguments: &Value,
) -> Result<RoleOperation> {
    ensure!(
        role_tool_names(role)?.iter().any(|allowed| allowed == name),
        "Tool is outside the current role"
    );
    reserved_operation(name, arguments)
}

fn tool_by_name(name: &str) -> Result<&'static Tool> {
    TOOLS
        .iter()
        .find(|tool| tool.name == name)
        .context("Unknown role tool")
}

pub(super) fn tool_schema(name: &str) -> Result<Value> {
    Ok(tool_by_name(name)?.schema())
}

pub(crate) fn reserved_operation(name: &str, arguments: &Value) -> Result<RoleOperation> {
    tool_by_name(name)?.operation(arguments)
}

/// AGY includes its own tool presentation and scheduling fields in the native
/// callback. The MCP report only contains the fields declared by our server.
pub(crate) fn native_functional_report(
    arguments: &Value,
) -> Result<crate::domain::RoleResultReport> {
    let mut args = arguments
        .as_object()
        .context("Expected native functional report arguments")?
        .clone();
    for key in [
        "explanation",
        "toolSummary",
        "toolAction",
        "waitForPreviousTools",
    ] {
        args.remove(key);
    }
    match reserved_operation("report_functional", &Value::Object(args))? {
        RoleOperation::Report { report } => Ok(report),
        _ => anyhow::bail!("Expected the functional report operation"),
    }
}

async fn call(
    tools: &[&Tool],
    params: &Value,
    socket: &Path,
    credential: &str,
    attended: bool,
) -> Result<Value> {
    let tool = tools
        .iter()
        .find(|tool| params["name"] == tool.name)
        .context("Unknown role tool")?;
    let empty = json!({});
    let args = params.get("arguments").unwrap_or(&empty);
    let discovery = attended
        && credential.starts_with("agy-role-")
        && super::agy_directory::query(tool.name, args)?.is_some();
    let operation = if discovery {
        RoleOperation::McpTool {
            name: tool.name.into(),
            arguments: args.clone(),
        }
    } else {
        tool.operation(args)?
    };
    let paged = matches!(
        operation,
        RoleOperation::ContextIndex | RoleOperation::ContextPage { .. }
    );
    let request = RoleRequest {
        credential: credential.into(),
        operation: if attended {
            RoleOperation::McpTool {
                name: tool.name.into(),
                arguments: params.get("arguments").unwrap_or(&empty).clone(),
            }
        } else {
            operation
        },
    };
    let response = task_cli::request(socket, &request).await?;
    let text = serde_json::to_string(&response.result)?;
    ensure!(
        !paged || text.len() + 1 <= crate::operations::ROLE_CONTEXT_OUTPUT_BYTES,
        "Oversized role context page"
    );
    Ok(json!({"content":[{"type":"text","text":text}]}))
}

async fn connected_tools(
    socket: &Path,
    credential: &str,
    expected_role: Option<&str>,
    names: &[String],
) -> Result<Vec<&'static Tool>> {
    let request = RoleRequest {
        credential: credential.into(),
        operation: RoleOperation::ContextRole,
    };
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        task_cli::request(socket, &request),
    )
    .await
    .context("Timed out connecting the role helper to AgentPane")??;
    let role = response
        .result
        .as_str()
        .context("Missing role in AgentPane connection response")?;
    ensure!(
        expected_role.is_none_or(|expected| expected == role),
        "The attached session has a different workflow role"
    );
    let allowed = role_tool_names(role)?;
    // Qualification can explicitly prescribe the existing whole-context operation.
    ensure!(
        names.iter().all(|name| name == "context"
            || (role != "single_agent" && name == "report_functional")
            || allowed.contains(name)),
        "The requested tool is outside the attached workflow role"
    );
    let names = if names.is_empty() { &allowed } else { names };
    let tools: Vec<_> = TOOLS
        .iter()
        .filter(|t| names.iter().any(|name| name == t.name))
        .collect();
    ensure!(
        !tools.is_empty() && tools.len() == names.len(),
        "Expected unique supported role tools"
    );
    Ok(tools)
}

pub(crate) async fn serve(
    socket: &Path,
    credential: &str,
    expected_role: Option<&str>,
    names: &[String],
) -> Result<()> {
    let mut input = BufReader::new(tokio::io::stdin());
    let mut output = tokio::io::stdout();
    let mut tools = None;
    let mut listed = false;
    let mut frame = Vec::new();
    loop {
        frame.clear();
        let size = (&mut input)
            .take(FRAME_LIMIT as u64 + 1)
            .read_until(b'\n', &mut frame)
            .await?;
        if size == 0 {
            return Ok(());
        }
        ensure!(
            size <= FRAME_LIMIT && frame.ends_with(b"\n"),
            "Invalid MCP frame size"
        );
        let message: Value = serde_json::from_slice(&frame)?;
        let method = message["method"].as_str().context("Missing MCP method")?;
        ensure!(message["jsonrpc"] == "2.0", "Unsupported RPC version");
        let Some(id) = message.get("id") else {
            continue;
        };
        ensure!(id.is_string() || id.is_number(), "Invalid MCP request ID");
        let params = &message["params"];
        let mut reply = json!({"jsonrpc":"2.0", "id":id});
        let result = match (method, tools.as_deref()) {
            ("initialize", None) => {
                let requested = params["protocolVersion"]
                    .as_str()
                    .context("Missing MCP protocol version")?;
                let version = match requested {
                    "2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25" => requested,
                    _ => "2025-06-18",
                };
                tools = Some(connected_tools(socket, credential, expected_role, names).await?);
                json!({"protocolVersion":version,"capabilities":{"tools":{}},
                    "instructions":"Use these tools for AgentPane role operations. For an ordinary TRIP task, call context_index and follow the returned cursors with context_page until every section is complete. For Single agent, read context. For qualification, follow the prescribed steps and retained recall restrictions. Submit the task's required outcome, evidence and metadata as the report tool's JSON argument. Reports and phase requests are checked by AgentPane.",
                    "serverInfo":{"name":"agentpane-role","version":env!("CARGO_PKG_VERSION")}})
            }
            ("ping", _) => json!({}),
            ("tools/list", Some(tools)) => {
                json!({"tools":tools.iter().map(|tool| {
                    let mut schema = tool.schema();
                    if names.is_empty() && credential.starts_with("agy-role-") && matches!(tool.name,"context"|"context_index") {
                        schema["inputSchema"]["properties"]["directory"] = json!({"type":"string","description":"To list files, pass . or a checkout-relative directory. Omit for task context."});
                        schema["inputSchema"]["properties"]["after"] = json!({"type":"string","description":"Use next_after from a previous directory page."});
                    }
                    schema
                }).collect::<Vec<_>>()})
            }
            ("tools/call", Some(tools)) => {
                match call(
                    tools,
                    params,
                    socket,
                    credential,
                    names.is_empty() || credential.starts_with("agy-role-"),
                )
                .await
                {
                    Ok(value) => value,
                    Err(error) => {
                        json!({"isError":true,"content":[{"type":"text","text":error.to_string()}]})
                    }
                }
            }
            _ => {
                reply["error"] = json!({"code":-32601,"message":"Unsupported role tool method"});
                Value::Null
            }
        };
        if reply.get("error").is_none() {
            reply["result"] = result;
        }
        let mut encoded = serde_json::to_vec(&reply)?;
        encoded.push(b'\n');
        output.write_all(&encoded).await?;
        output.flush().await?;
        if method == "tools/list" && !listed {
            let operation = match tools.as_deref() {
                Some(catalog) if credential.starts_with("agy-role-") => {
                    RoleOperation::AgyToolsListed {
                        names: catalog.iter().map(|tool| tool.name.to_owned()).collect(),
                    }
                }
                Some(_) if names.is_empty() => RoleOperation::McpToolsListed,
                _ => continue,
            };
            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                task_cli::request(
                    socket,
                    &RoleRequest {
                        credential: credential.into(),
                        operation,
                    },
                ),
            )
            .await
            .context("Timed out recording the current role tool inventory")??;
            listed = true;
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::providers) fn reference_page() -> (String, Value) {
        let revision = "ab".repeat(32);
        let scope = "cd".repeat(16);
        let cursor = format!("v1:lessons:0:{}:{scope}", &revision[..32]);
        let chunk = json!([{
            "provider":"claude","reference":"assessment-17","revision":"source-v3",
            "observation":"The service process starts before the readiness endpoint responds."
        }]);
        let page = json!({
            "v":1,"section":"lessons","revision":revision,"scope":scope,
            "page":0,"pages":1,"next":null,"encoding":"utf8_json_chunk","chunk":chunk.to_string()
        });
        (cursor, page)
    }

    pub(in crate::providers) async fn reply_with_page(
        listener: tokio::net::UnixListener,
        expected: RoleOperation,
        page: &Value,
    ) -> Result<()> {
        let (mut stream, _) = listener.accept().await?;
        let mut line = String::new();
        BufReader::new(&mut stream).read_line(&mut line).await?;
        let request = RoleRequest::decode_frame(line.as_bytes())?;
        assert_eq!(request.credential, "fixture");
        assert_eq!(json!(request.operation), json!(expected));
        let response = json!({"ok":true,"result":page,"error":null});
        stream.write_all(format!("{response}\n").as_bytes()).await?;
        Ok(())
    }

    pub(in crate::providers) fn assert_returned_page(text: &Value, page: &Value) -> Result<()> {
        let text = text.as_str().context("Missing context page text")?;
        assert_eq!(text, page.to_string());
        let returned: Value = serde_json::from_str(text)?;
        let chunk: Value =
            serde_json::from_str(returned["chunk"].as_str().context("Missing chunk")?)?;
        assert_eq!(chunk[0]["reference"], "assessment-17");
        assert_eq!(chunk[0]["revision"], "source-v3");
        Ok(())
    }

    #[tokio::test]
    async fn explorer_returns_reference_page_as_mcp_text() -> Result<()> {
        let socket =
            std::env::temp_dir().join(format!("agy-{}.sock", uuid::Uuid::new_v4().simple()));
        let listener = tokio::net::UnixListener::bind(&socket)?;
        let tools = role_tool_names("explorer")?
            .iter()
            .map(|name| tool_by_name(name))
            .collect::<Result<Vec<_>>>()?;
        let (cursor, page) = reference_page();
        let params = json!({"name":"context_page","arguments":{"cursor":cursor}});
        let expected = RoleOperation::McpTool {
            name: "context_page".into(),
            arguments: json!({"cursor":cursor}),
        };
        let result = tokio::try_join!(
            call(&tools, &params, &socket, "fixture", true),
            reply_with_page(listener, expected, &page)
        );
        tokio::fs::remove_file(socket).await?;
        let (returned, ()) = result?;
        assert_eq!(returned["content"][0]["type"], "text");
        assert_returned_page(&returned["content"][0]["text"], &page)
    }

    #[tokio::test]
    async fn connection_checks_the_live_role_before_advertising_tools() {
        let socket =
            std::env::temp_dir().join(format!("agy-{}.sock", uuid::Uuid::new_v4().simple()));
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let peer = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut line = String::new();
                BufReader::new(&mut stream)
                    .read_line(&mut line)
                    .await
                    .unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&line).unwrap(),
                    json!({"generation":crate::protocol::GENERATION,
                           "request":{"kind":"context_role","credential":"fixture"}})
                );
                stream
                    .write_all(b"{\"ok\":true,\"result\":\"explorer\",\"error\":null}\n")
                    .await
                    .unwrap();
            }
        });
        let tools = connected_tools(&socket, "fixture", None, &[])
            .await
            .unwrap();
        assert_eq!(
            tools.iter().map(|t| t.name).collect::<Vec<_>>(),
            ["context_index", "context_page", "report"]
        );
        assert!(connected_tools(&socket, "fixture", Some("manager"), &[])
            .await
            .is_err());
        assert!(
            connected_tools(&socket, "fixture", None, &["yield_lane".into()])
                .await
                .is_err()
        );
        peer.await.unwrap();
        std::fs::remove_file(socket).unwrap();
    }

    #[test]
    fn qualification_tools_preserve_the_native_report_contract() {
        let tool = TOOLS
            .iter()
            .find(|tool| tool.name == "report_functional")
            .unwrap();
        let hash = "a".repeat(64);
        let args = json!({"operation_id":"probe", "observation":{"status":"passed","challenge":"nonce","binding_hash":hash,"session_mode":"retained"}});
        let RoleOperation::Report { report } = tool.operation(&args).unwrap() else {
            panic!("expected a report")
        };
        let expected = crate::domain::parse_functional_role_report_args(&[
            "--functional-v2".into(),
            "--operation-id=probe".into(),
            "--status=passed".into(),
            format!("--binding-hash={hash}"),
            "--challenge=nonce".into(),
            "--session-mode=retained".into(),
        ])
        .unwrap();
        let mut native = args.clone();
        native["explanation"] = "Record the observation".into();
        native["toolSummary"] = "Report result".into();
        native["toolAction"] = "Reporting".into();
        native["waitForPreviousTools"] = true.into();
        assert_eq!(
            crate::store::json_hash(&native_functional_report(&native).unwrap()).unwrap(),
            crate::store::json_hash(&expected).unwrap()
        );
        assert!(tool.operation(&native).is_err());
        native["unexpected"] = true.into();
        assert!(native_functional_report(&native).is_err());
        assert_eq!(
            serde_json::to_value(report).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
        for invalid in [
            json!({"status":"passed","challenge":"nonce"}),
            json!({"status":"missing_context","session_mode":"fresh"}),
            json!({"status":"failed","failure_category":"not_observed"}),
            json!({"status":"missing_context","credential":"extra"}),
        ] {
            assert!(tool
                .operation(&json!({"operation_id":"probe", "observation":invalid}))
                .is_err());
        }
    }

    #[test]
    fn every_role_advertises_its_own_operations() {
        let reader = ["context_index", "context_page", "report"];
        for role in [
            "explorer",
            "plan_reviewer",
            "code_reviewer",
            "final_verifier",
        ] {
            assert_eq!(role_tool_names(role).unwrap(), reader);
        }
        let writer = role_tool_names("implementer").unwrap();
        assert_eq!(
            writer,
            ["context_index", "context_page", "report", "yield_lane"]
        );
        let manager = role_tool_names("manager").unwrap();
        for tool in TOOLS {
            let expected = !matches!(tool.name, "context" | "yield_lane" | "report_functional");
            assert_eq!(
                manager.iter().any(|name| name == tool.name),
                expected,
                "{}",
                tool.name
            );
        }
        assert!(manager
            .iter()
            .chain(&writer)
            .all(|name| TOOLS.iter().any(|t| t.name == name)));
        assert_eq!(
            role_tool_names("single_agent").unwrap(),
            ["context", "report"]
        );
        assert!(role_tool_names("owner").is_err());
    }

    #[tokio::test]
    async fn role_tools_reject_native_events_and_caller_supplied_authority_before_ipc() {
        let tools: Vec<_> = TOOLS.iter().filter(|tool| tool.name != "report").collect();
        let socket = Path::new("/nonexistent/agentpane-role-tools-test");
        for (name, args, expected) in [
            ("report", json!({}), "Unknown role tool"),
            ("hook", json!({}), "Unknown role tool"),
            ("permission_request", json!({}), "Unknown role tool"),
            (
                "context_index",
                json!({"kind":"hook"}),
                "Unexpected or missing",
            ),
            (
                "context_index",
                json!({"credential":"other"}),
                "Unexpected or missing",
            ),
            (
                "context_page",
                json!({"cursor":"wrong"}),
                "role context cursor",
            ),
            (
                "configure_lanes",
                json!({"input":"wrong"}),
                "Expected a role input object",
            ),
        ] {
            let error = call(
                &tools,
                &json!({"name":name,"arguments":args}),
                socket,
                "fixture",
                true,
            )
            .await
            .unwrap_err();
            assert!(error.to_string().contains(expected), "{name}: {error}");
        }
    }
}
