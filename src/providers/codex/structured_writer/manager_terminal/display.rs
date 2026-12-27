use super::*;

// The terminal sees a presentation of the Manager's validated thread. It never
// resumes a provider session, reads account data or enumerates local history.
pub(super) fn reply(method: &str, params: &Value, launch: &Value, init: &Value) -> Option<Value> {
    let thread = &launch["thread"];
    let effort = launch["reasoningEffort"].as_str()?;
    let description = match effort {
        "medium" => "Medium",
        "high" => "High",
        "ultra" => "Ultra",
        _ => return None,
    };
    let id = thread["id"].as_str().filter(|id| !id.is_empty())?;
    let bound = params["threadId"] == id;
    if !params["threadId"].is_null() && !bound {
        return None;
    }

    Some(match method {
        "initialize" => json!({
            "userAgent": init["userAgent"].as_str()?,
            "codexHome": init["codexHome"].as_str()?,
            "platformFamily": init["platformFamily"].as_str()?,
            "platformOs": init["platformOs"].as_str()?,
        }),
        // Only the private server uses the normal CLI sign-in.
        "account/read" => json!({"requiresOpenaiAuth": false, "account": null}),
        "account/bedrock/checkGovCloudRequirements" => {
            json!({"isGovCloud": false, "shouldWarn": false})
        }
        "config/read" => json!({
            "config": {"model": MODEL, "model_reasoning_effort": effort,
                "approval_policy": "never", "sandbox_mode": "read-only"},
            "origins": {}
        }),
        "configRequirements/read" => {
            json!({"requirements": null, "supportsIndependentSpeedModes": false})
        }
        "modelProvider/list" => {
            json!({"data": [], "defaultProviderId": "openai", "canChangeDefault": false})
        }
        "model/list" => json!({"data": [{
            "id": MODEL, "model": MODEL, "displayName": MODEL, "description": "Manager",
            "hidden": false, "isDefault": true, "supportsPersonality": false,
            "inputModalities": ["text"], "defaultReasoningEffort": effort,
            "supportedReasoningEfforts": [{"reasoningEffort": effort, "description": description}]
        }], "nextCursor": null}),
        "collaborationMode/list" | "hooks/list" | "skills/list" | "plugin/installed" => {
            json!({"data": [], "nextCursor": null})
        }
        "thread/read" if bound => json!({"thread": visible_thread(thread, effort)}),
        "thread/resume" if bound => {
            // Only the TUI's metadata-only resume request is valid. Reject all
            // overrides, including a path, history, policy or tool selection.
            if params["excludeTurns"] != true
                || params.as_object()?.iter().any(|(key, value)| {
                    !value.is_null() && !matches!(key.as_str(), "threadId" | "excludeTurns")
                })
            {
                return None;
            }
            json!({
                "thread": visible_thread(thread, effort), "model": MODEL, "modelProvider": "openai",
                "cwd": launch["cwd"], "reasoningEffort": effort, "instructionSources": [],
                "approvalPolicy": "never", "approvalsReviewer": "user",
                "sandbox": {"type": "readOnly", "networkAccess": launch["sandbox"]["networkAccess"]}
            })
        }
        // The TUI checks the loaded thread for an active turn after its first
        // history page. Other tasks, rollouts and command results stay private.
        "thread/loaded/list" => json!({"data": [id], "nextCursor": null}),
        "thread/list" => empty_page(),
        "thread/items/list" | "thread/turns/list" if bound => empty_page(),
        "thread/goal/get" if bound => json!({"goal": null}),
        _ => return None,
    })
}

fn empty_page() -> Value {
    json!({"data": [], "nextCursor": null, "backwardsCursor": null})
}

fn visible_thread(thread: &Value, effort: &str) -> Value {
    json!({
        "id": thread["id"], "sessionId": thread["sessionId"], "cwd": thread["cwd"],
        "ephemeral": false, "historyMode": "paginated", "modelProvider": "openai",
        "model": MODEL, "reasoningEffort": effort, "source": "cli",
        "createdAt": thread["createdAt"], "updatedAt": thread["updatedAt"],
        "recencyAt": thread["recencyAt"], "cliVersion": thread["cliVersion"],
        "canAcceptDirectInput": true, "preview": "", "status": {"type": "idle"}, "turns": []
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manager_metadata_is_scoped_and_never_changes_the_provider() {
        let launch = json!({
            "thread": {"id": "manager", "path": "private", "turns": ["private"], "preview": "private"},
            "reasoningEffort": "medium", "instructionSources": ["private"], "config": {"extra": "private"}
        });
        let display = |method: &str, params: &Value| reply(method, params, &launch, &Value::Null);
        let bound = json!({"threadId": "manager", "excludeTurns": true});
        for method in [
            "thread/read",
            "thread/resume",
            "thread/items/list",
            "thread/turns/list",
            "thread/goal/get",
        ] {
            assert!(display(method, &json!({})).is_none());
            assert!(display(method, &json!({"threadId": "other", "excludeTurns": true})).is_none());
            let result = display(method, &bound).expect("bound metadata");
            assert!(!result.to_string().contains("private"));
        }
        assert_eq!(
            display("thread/resume", &bound).unwrap()["reasoningEffort"],
            "medium"
        );
        assert_eq!(
            display("config/read", &json!({})).unwrap()["config"]["model_reasoning_effort"],
            "medium"
        );
        assert_eq!(
            display("model/list", &json!({})).unwrap()["data"][0]["defaultReasoningEffort"],
            "medium"
        );
        let mut ultra = launch.clone();
        ultra["reasoningEffort"] = "ultra".into();
        let models = reply("model/list", &json!({}), &ultra, &Value::Null).unwrap();
        assert_eq!(models["data"][0]["defaultReasoningEffort"], "ultra");
        assert_eq!(
            models["data"][0]["supportedReasoningEfforts"],
            json!([
                {"reasoningEffort":"ultra","description":"Ultra"}
            ])
        );
        for field in [
            "path",
            "history",
            "cwd",
            "sandbox",
            "permissions",
            "approvalPolicy",
            "config",
            "model",
            "dynamicTools",
            "excludeTurns",
        ] {
            let mut request = bound.clone();
            request[field] = Value::Bool(false);
            assert!(display("thread/resume", &request).is_none());
        }
        for method in [
            "thread/start",
            "thread/fork",
            "turn/start",
            "turn/steer",
            "account/login/start",
            "config/value/write",
        ] {
            assert!(display(method, &bound).is_none());
        }
        assert_eq!(
            display("thread/list", &json!({})).unwrap()["data"],
            json!([])
        );
        assert_eq!(
            display("thread/loaded/list", &json!({})).unwrap()["data"],
            json!(["manager"])
        );
    }
}
