use super::{print_control, WorkflowArgs, WorkflowCliCommand};
use crate::config::InstancePaths;
use crate::control::{self, ControlRequest};
use crate::domain::{ChatPlanHead, ChatPlanLookup, ChatPlanQuery, ChatPlanThread};
use anyhow::{anyhow, bail, Context, Result};
use std::io::Read;

const MAX_INPUT_REQUEST_BYTES: usize = 32 * 1024;

fn read_json_file<T: serde::de::DeserializeOwned>(path: &std::path::Path) -> Result<T> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))
}

async fn plan_input<T: serde::de::DeserializeOwned + Send + 'static>(limit: usize) -> Result<T> {
    tokio::task::spawn_blocking(move || {
        let mut bytes = Vec::new();
        std::io::stdin()
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            bail!("The supplied Chat plan request is too large.")
        }
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("Check the Chat plan JSON on stdin."))
    })
    .await?
}

pub(super) async fn run_workflow(args: WorkflowArgs) -> Result<()> {
    use crate::domain::{CheckAuthorizationDecision, CheckAuthorizationLifetime, WorkflowCommand};
    use crate::workflow::chat_plans;
    let explicit = args.operation_id.is_some();
    if !explicit
        && matches!(
            &args.command,
            WorkflowCliCommand::SaveChatPlan(_)
                | WorkflowCliCommand::ApproveChatPlan(_)
                | WorkflowCliCommand::CreateChatDrafts(_)
        )
    {
        bail!("Supply workflow --operation-id UUID before the Chat plan command.")
    }
    let operation_id = args
        .operation_id
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let command = match args.command {
        WorkflowCliCommand::SaveChatPlan(reference) => WorkflowCommand::SaveChatPlan {
            operation_id,
            thread: reference.into(),
            plan: plan_input(chat_plans::MAX_PLAN_BYTES).await?,
        },
        WorkflowCliCommand::ApproveChatPlan(plan) => WorkflowCommand::ApproveChatPlan {
            operation_id,
            thread: plan.reference.into(),
            head: ChatPlanHead {
                version: plan.version,
                digest: plan.digest,
            },
        },
        WorkflowCliCommand::CreateChatDrafts(plan) => WorkflowCommand::CreateChatDrafts {
            operation_id,
            thread: plan.reference.into(),
            head: ChatPlanHead {
                version: plan.version,
                digest: plan.digest,
            },
        },
        WorkflowCliCommand::ChatPlanStatus {
            reference,
            version,
            idea,
            task,
            inputs,
        } => {
            let thread = ChatPlanThread::from(reference);
            let lookup = match (explicit, inputs, version, idea, task) {
                (true, false, None, None, None) => {
                    let command: WorkflowCommand =
                        plan_input(chat_plans::MAX_PLAN_BYTES + 4096).await?;
                    chat_plans::validate(&command)?;
                    if command.operation_id() != operation_id
                        || command.chat_plan_thread() != Some(&thread)
                    {
                        bail!("Supply the original operation ID and project Chat reference.")
                    }
                    ChatPlanLookup::Operation {
                        command: Box::new(command),
                    }
                }
                (false, true, None, None, None) => ChatPlanLookup::Inputs {
                    request: plan_input(MAX_INPUT_REQUEST_BYTES).await?,
                },
                (false, false, version, None, None) => ChatPlanLookup::Review { version },
                (false, false, None, Some(idea_id), None) => ChatPlanLookup::Idea { idea_id },
                (false, false, None, None, Some(task_id)) => ChatPlanLookup::Task { task_id },
                _ => bail!("Choose one version, idea, task, operation or set of inputs to check."),
            };
            let paths = InstancePaths::resolve(args.data_dir)?;
            let request = ControlRequest::ChatPlanStatus {
                query: ChatPlanQuery { thread, lookup },
            };
            let response = control::request(&paths.control_socket, &request).await?;
            if explicit && response.result["receipt"].is_null() {
                eprintln!("The request is still unconfirmed. Check again before retrying.");
            }
            println!("{}", serde_json::to_string_pretty(&response.result)?);
            return Ok(());
        }
        WorkflowCliCommand::SaveConfiguration {
            project,
            expected_revision,
            file,
        } => WorkflowCommand::SaveExecutionConfiguration {
            operation_id,
            project_id: project,
            expected_revision,
            configuration: read_json_file(&file)?,
        },
        WorkflowCliCommand::SaveProfile {
            project,
            profile,
            expected_version,
            file,
        } => WorkflowCommand::SaveAgentProfile {
            operation_id,
            project_id: project,
            profile_id: profile,
            expected_version,
            profile: read_json_file(&file)?,
        },
        WorkflowCliCommand::PrepareAdmission {
            project,
            profile_revision,
            configuration,
            replace_admission_id,
        } => WorkflowCommand::PrepareProfileAdmission {
            operation_id,
            project_id: project,
            profile_revision_id: profile_revision,
            execution_config_revision_id: configuration,
            replace_admission_id,
        },
        WorkflowCliCommand::ProbeAdmission { project, admission } => {
            WorkflowCommand::ProbeProfileAdmission {
                expectation: None,
                operation_id,
                project_id: project,
                admission_id: admission,
            }
        }
        WorkflowCliCommand::ActivateFirstUse { project, admission } => {
            WorkflowCommand::ActivateFirstUse {
                operation_id,
                project_id: project,
                admission_id: admission,
            }
        }
        WorkflowCliCommand::ActivateAdmission {
            project,
            admission,
            probe_task,
            attempt,
        } => WorkflowCommand::ActivateProfileAdmission {
            operation_id,
            project_id: project,
            admission_id: admission,
            probe_task_id: probe_task,
            attempt_id: attempt,
        },
        WorkflowCliCommand::Resume {
            task,
            attempt,
            expected_version,
            session,
            transcript_epoch,
            message,
        } => WorkflowCommand::ResumeRun {
            operation_id,
            task_id: task,
            attempt_id: attempt,
            expected_version,
            session_id: session,
            transcript_epoch,
            message,
        },
        WorkflowCliCommand::SetDefault {
            project,
            expected_version,
            family,
            preset,
        } => WorkflowCommand::SetProjectWorkflowDefault {
            operation_id,
            project_id: project,
            expected_version,
            family: family.parse().map_err(|error: String| anyhow!(error))?,
            preset: preset
                .map(|value| value.parse())
                .transpose()
                .map_err(|error: String| anyhow!(error))?
                .unwrap_or_default(),
        },
        WorkflowCliCommand::CreateTask {
            project,
            title,
            description,
            criteria,
            priority,
            selection,
        } => WorkflowCommand::CreateTask {
            starting_branch: None,
            operation_id,
            project_id: project,
            title,
            description,
            acceptance_criteria: Some(criteria),
            priority,
            selection: selection.selection(true)?,
        },
        WorkflowCliCommand::SetTaskWorkflow {
            task,
            expected_version,
            selection,
        } => WorkflowCommand::SetTaskWorkflow {
            operation_id,
            task_id: task,
            expected_version,
            selection: selection
                .selection(false)?
                .ok_or_else(|| anyhow!("--family is required"))?,
        },
        WorkflowCliCommand::AuthorizeCheck {
            task,
            attempt,
            check,
            command_hash,
            scope_hash,
            deny,
            lifetime,
        } => WorkflowCommand::AuthorizeCheck {
            operation_id,
            task_id: task,
            attempt_id: attempt,
            check_id: check,
            exact_command_hash: command_hash,
            scope_hash,
            decision: if deny {
                CheckAuthorizationDecision::Denied
            } else {
                CheckAuthorizationDecision::Authorized
            },
            lifetime: if lifetime == "run" {
                CheckAuthorizationLifetime::Run
            } else {
                CheckAuthorizationLifetime::Once
            },
        },
        WorkflowCliCommand::Accept {
            task,
            attempt,
            expected_version,
            result,
            candidate,
            guidance_change_hash,
        } => WorkflowCommand::AcceptResult {
            operation_id,
            task_id: task,
            attempt_id: attempt,
            expected_version,
            result_binding_id: result,
            candidate_hash: candidate,
            guidance_change_hash,
        },
        WorkflowCliCommand::RequestRework {
            task,
            attempt,
            expected_version,
            result,
            candidate,
            feedback,
        } => WorkflowCommand::RequestRework {
            operation_id,
            task_id: task,
            attempt_id: attempt,
            expected_version,
            result_binding_id: result,
            candidate_hash: candidate,
            feedback,
        },
    };
    if command.chat_plan_thread().is_some() {
        chat_plans::validate(&command)?;
        eprintln!("Operation ID {}", command.operation_id());
    }
    print_control(
        &InstancePaths::resolve(args.data_dir)?,
        ControlRequest::WorkflowCommand { command },
    )
    .await
}
