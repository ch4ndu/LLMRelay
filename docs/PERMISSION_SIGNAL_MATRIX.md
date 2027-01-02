# Permission and provider signals

A live terminal can show the service’s permission request beside its
output. Check the owning session and review the exact action. An answer
recorded by the service may still await delivery. Confirmed delivery
does not establish the outcome of the requested command.

Use **Queue** to find the task. Open **Review permission** for a specific
request or [Watch](TASKDECK_MANAGER.md) for a prompt inside the agent’s
terminal. Open **Tasks → Sessions and permissions** to inspect the session
and its [access rules](SECURITY.md#action-permissions).

## What needs a decision?

| What you see | What it establishes | What to do |
| --- | --- | --- |
| A current request with Allow once or Deny | AgentPane has a request you can answer. The role, tool, folder and scope matter. | Check the details and choose once. Use a wider rule only when offered and intended. |
| Answered in the agent | The service matched a native outcome to that request. | Inspect the outcome. Leave other requests pending until each is resolved. |
| Response pending | The app recorded a choice. Delivery may still be in progress. | Choose Check again before acting. |
| Delivery unconfirmed or unknown | The service cannot establish whether the session received the reply. | Inspect saved output and refresh. Never answer again solely because a reply was lost. |
| Your reply reached the session | The session received the decision. The tool can still fail. | Verify the tool result, affected files and any required checks. |
| Response not delivered | Delivery failed for that request. | Refresh the task. Use only the recovery action offered for the current request. |
| A saved rule | A matching future action may be covered within the rule’s scope and lifetime. | Check the session and project rules. Revoke a rule to stop future use. Review earlier decisions separately. |
| Checks run by AgentPane | A service-managed check needs its own approval or has a matching rule. | Verify the command and folder. This choice gives the agent no additional access. |
| A plan, file authorization or result review | A workflow decision is due. | Review the current plan, access or result. Each choice applies to its own step. Publication and merge require separate decisions. |

A request can have a recorded decision, a delivery state and a native
outcome. These describe different events for the same request. Count it
as waiting only while the current request is actionable. Review **Request
and delivery details** for correlation. A terminal message alone cannot
settle an AgentPane request.

## Prompts and waits outside the permission list

| Signal | Where to check | Limit |
| --- | --- | --- |
| Trust, sign-in or a prompt in a provider terminal | Open Watch, check the session and folder, then use Take keyboard if available. Choose Finish typing afterward. | Some prompts appear only in the terminal. A generic notification cannot create a reusable grant. |
| Dismiss notice | Check the same session and any open requests. | Dismissal hides the displayed notice. It leaves the prompt and task state unchanged. |
| Guidance queued or sent | Check the current Manager, delivery record and output. | Writing text does not establish that the Manager acted on it. Inspect an uncertain send before retrying. |
| Session open, quiet output or no new events | Check Watch, task Activity and While away. | A live process can still be waiting. Silence cannot establish success, failure or approval. |
| Provider limit or failed turn | Read the recorded hold, check the account and follow [recovery](OPERATIONS.md#provider-capacity-and-usage-recovery). | A cooldown cannot predict a quota reset. Missing signals remain unknown. |
| Report received | Inspect the report, checks and current revision. | Receipt, independent review, acceptance and delivery each have separate evidence. |

## On a paired phone

Monitoring is the default. The Mac can grant Manager guidance and supported
one-time decisions separately. From **Needs you**, verify the project, role
and request before responding. A phone cannot create a reusable permission
rule. If someone already answered, the session changed or connectivity was
lost, refresh and verify the outcome on the Mac. Use the Mac for native
terminal prompts and unsupported requests.

See [phone actions](../mobile/README.md#when-a-task-needs-you),
[notification behavior](OPERATIONS.md#permission-notices-and-appearance)
and [native resolution](SECURITY.md#observed-native-resolution-and-notification-identity).
Check [provider compatibility](PROVIDER_COMPATIBILITY.md) for the exact build,
role and folder. A successful sign-in, Chat turn or writer test alone cannot
qualify an interactive Manager.
