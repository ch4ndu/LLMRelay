# Slack Remote

[Slack Remote milestone](MILESTONES.md#slack-remote) · [Trial](#decide-after-the-joint-trial) · [Laptop setup](#one-time-laptop-setup) · [Later options](#possible-extensions)

**Proposal only.** Start with optional notifications from the Mac.

The Mac and phone clients are integrated locally. AgentPane has no Slack
setup flow yet. First measure how quickly the paired Android and iPhone
apps alert you to Manager questions and tool decisions. If important waits
go unnoticed, pilot one-way alerts from the awake Mac to a private channel.
If the phone alerts are timely, defer Slack.

The Mac runs agents and checks every decision. Use the paired phone or
the Mac to act. A Slack notification can reach the user while the phone
is off the LAN and Tailscale is disconnected. The user can reconnect and
open **Needs you** to check the current request.

## Decide after the joint trial

Android requests a 15-minute periodic background job. iPhone requests a refresh no earlier than 15 minutes after scheduling. Neither [Android](https://developer.android.com/reference/android/app/job/JobInfo.Builder#setPeriodic(long)) nor [iOS](https://developer.apple.com/documentation/backgroundtasks/bgtaskrequest/earliestbegindate) guarantees a prompt check. A Mac-triggered message could reach the user sooner, but [Slack notification settings](https://slack.com/help/articles/201355156-Configure-your-Slack-notifications), connectivity and quiet hours still affect delivery.

1. Run the [joint trial](../mobile/README.md#joint-trial-on-android-and-iphone) on LAN and then Tailscale. Keep the current Android polling interval for the comparison.
2. On **each phone**, trigger a Manager question and a supported permission request. Repeat with the phone locked for 30 minutes, the app backgrounded, cellular with Tailscale, low-power mode and multiple tasks waiting.
3. Record when the Mac started waiting, when the phone showed an alert and when the user could act. Count missed, stale and duplicate alerts. Check whether a delay left work idle.
4. If the trial exposes a gap, repeat with Slack enabled, including a run with Tailscale disconnected. Measure alert arrival separately from reconnecting and answering. Compare the benefit with native push before expanding Slack.

## Slack 1 · Outbound alerts

Reuse the Mac's [attention and notification handling](OPERATIONS.md#background-service-and-menu-bar). Keep event selection, privacy, quiet hours and duplicate suppression common to notification destinations. Track delivery separately for each destination so a macOS notification cannot suppress a requested Slack alert.

| After the user opts in | Events |
| --- | --- |
| Enabled by default | Manager guidance needed, permission decision required, blocked task, provider sign-in failure or usage limit, human review needed, ready to create a PR |
| When linked PR tracking is available | CI failure on the tracked revision |
| Optional | Task completed, daily digest, while-away summary |
| Off by default | Review rounds, stage changes, agent starts and stops |

Start with generic text. Allow users to share project names, task titles or short summaries separately per project. Keep source, diffs, commands, file paths, raw logs, private conversations, credentials and permission details out of Slack. Anyone with channel access may see posted content, and workspace retention rules apply.

**Default alert**

> AgentPane needs your attention. Open **Needs you** to review the request.

**With project names and summaries enabled**

> AgentPane · Gallery · The Manager needs guidance. Work is waiting for your reply.

Send one alert per distinct wait. On setup or restart, establish a quiet baseline. Recheck the wait before sending or retrying. Cancel queued posts when the user disables Slack or removes a project. Coalesce bursts, honor quiet hours and distinguish a rejected post from an unknown outcome. Never replay an uncertain post blindly. Slack accepting a message does not prove the user saw it.

### One-time laptop setup

These are proposed AgentPane controls. The pilot uses [Slack incoming webhooks](https://docs.slack.dev/messaging/sending-messages-using-incoming-webhooks/). It requires no inbound port, public AgentPane endpoint, Socket Mode, MCP server, provider plugin or AI call. Slack Desktop is optional.

1. Choose a workspace that permits project notifications. Join or create a private channel and check who can read it. Obtain workspace app approval if required.
2. In a Mac browser, create or select a dedicated app in [Slack app settings](https://api.slack.com/apps). Enable **Incoming Webhooks**, choose **Add New Webhook to Workspace**, select the channel and authorize it.
3. In **AgentPane → Settings → Notifications → Slack**, paste the webhook URL into a masked field. Store it in macOS Keychain. Treat it as a secret and exclude it from logs, screenshots and exported settings.
4. Select projects, events, disclosure preferences and quiet hours. Send a generic test notification. Confirm it reaches the intended channel and that Slack on the phone alerts you on cellular. Enable notifications for all new messages in that channel if necessary.
5. Leave the Mac awake, online and running the [AgentPane service](OPERATIONS.md#background-service-and-menu-bar). The screen can be locked. **Close Window** leaves the service running. **Quit AgentPane** stops it.

Support disabling delivery and removing the stored URL. To invalidate a leaked URL, revoke it in Slack and configure a replacement. Test a revoked webhook, loss of connectivity, a resolved wait, restart and duplicate events before enabling routine alerts.

## Possible extensions

### Slack 2 · Open the right task

Offer a link that carries an opaque reference. Recheck the pairing, grant,
task and revision before displaying anything. A stale link can take an
authorized user back to Inbox. Opening a link never grants access or starts
work. Consider a short delay to suppress resolved waits and an optional digest.

### Slack 3 · Create a draft from a message

A message shortcut would need a separate interactive integration. Preview
the selected text and destination project, then save an editable draft once.
Treat imported messages as reference material. Saving a draft starts no
agent and grants no permission.

### Later evaluation

- **Slack 4 · Team sharing.** Reassess after the pilot. Define user identity, project
  access and explicit sharing consent before posting a review link or result.
- **Slack MCP.** Evaluate separately if an agent needs an authorized
  discussion through the user’s existing CLI tools. The outbound alert
  pilot needs only a webhook.

Keep task control, replies to Managers, conversations, permission decisions,
review, publication and merge inside AgentPane. A reaction, forwarded link
or Slack message cannot authorize them.
