# Slack Remote

[Slack Remote milestone](MILESTONES.md#slack-remote) · [Trial](#decide-after-the-joint-trial) · [Laptop setup](#one-time-laptop-setup) · [Later options](#possible-extensions)

**Slack 1 is an opt-in pilot for one-way alerts.** The Mac can send a
generic reminder to a private Slack channel when selected work needs
attention. Compare it with native Android and iPhone alerts before
relying on either for overnight work.

The Mac runs agents and checks every decision. Use the paired phone or
the Mac to act. A Slack notification can reach the user while the phone
is off the LAN and Tailscale is disconnected. The user can reconnect and
open **Needs you** to check the current request.

## Decide after the joint trial

Android requests a 15-minute periodic background job. iPhone requests a refresh no earlier than 15 minutes after scheduling. Neither [Android](https://developer.android.com/reference/android/app/job/JobInfo.Builder#setPeriodic(long)) nor [iOS](https://developer.apple.com/documentation/backgroundtasks/bgtaskrequest/earliestbegindate) guarantees a prompt check. A Mac-triggered message could reach the user sooner, but [Slack notification settings](https://slack.com/help/articles/201355156-Configure-your-Slack-notifications), connectivity and quiet hours still affect delivery.

1. Run the [joint trial](../mobile/README.md#joint-trial-on-android-and-iphone) on LAN and then Tailscale. Keep the current Android polling interval for the comparison.
2. On **each phone**, trigger a Manager question and a supported permission request. Repeat with the phone locked for 30 minutes, the app backgrounded, cellular with Tailscale, low-power mode and multiple tasks waiting.
3. Record when the Mac started waiting, when the phone showed an alert and when the user could act. Count missed, stale and duplicate alerts. Check whether a delay left work idle.
4. Repeat with Slack enabled, including a run with Tailscale disconnected. Measure alert arrival separately from reconnecting and answering. Compare the benefit with native push before expanding Slack.

## Slack 1 · Outbound alerts

The [menu app](OPERATIONS.md#background-service-and-menu-bar) checks the selected
data folder even when the main window is closed. Slack works independently of
macOS notification permissions. A Mac notification cannot suppress a Slack alert.

| Selection | Events |
| --- | --- |
| On after opt-in | Manager questions, actionable permission requests, confirmed blockers, sign-in problems, usage and capacity limits, human review and a reminder to review creating a pull request |
| Optional | Task completion |
| Outside the pilot | CI failures, digests, while-away summaries, routine progress, replies and task links |

The pull request reminder means a local result was accepted on its own
branch. It does not check GitHub or promise the branch is ready to publish.
Review the current state in AgentPane. Some provider prompts appear only
in Watch. Global issues and waits without a confirmed source can be absent.

### One-time laptop setup

1. Join or create a private channel. Check its membership and retention rules.
   Get workspace approval to install an app if required.
2. In [Slack app settings](https://api.slack.com/apps), create or select a dedicated
   app. Enable [Incoming Webhooks](https://docs.slack.dev/messaging/sending-messages-using-incoming-webhooks/).
   Choose **Add New Webhook to Workspace**, select the private channel and authorize it.
   This setup needs no bot token, public endpoint, inbound port, MCP server or AI call.
3. On the Mac, open **AgentPane → Settings → Notifications → Slack**.
   Paste the URL into **Incoming webhook URL** and choose **Save webhook**.
   Saving or replacing the URL turns off alerts and sends nothing. The URL stays
   in macOS Keychain. Treat it like a password. Keep it out of chats and screenshots.
4. Choose **Send generic test**. Confirm receipt in the intended channel and
   on your phone. Check Slack mobile notifications for that channel if needed.
   Once Slack accepts a request, phone delivery still depends on your settings
   and connection.
5. Under **Projects and privacy**, choose the projects to watch. Messages
   are generic unless you allow a project name, task title or fixed event
   summary for that project. Choose only labels that everyone in the channel
   can read. AgentPane omits some labels for safety.
6. Review **Events**, set local quiet hours if needed and enable **Send Slack
   alerts**. Equal start and end times silence automatic alerts all day.
   Leave the Mac awake and online with the menu app and service running.
   **Close Window** is fine. **Quit AgentPane** stops alerts.

### What gets sent

The default message is “AgentPane has an update. Open Queue in AgentPane.”
With summaries enabled, the alert can say “The Manager needs guidance.”
Look in **Needs you** for current requests. Find completed work under
**Just done** and open the accepted changes to review a possible PR.
A batch with different privacy settings keeps withheld updates generic.

AgentPane never adds source, commands, file paths, chat, raw errors or
permission details from a task to its alerts. Optional titles and project
names have separate controls. The filter skips some command-like and
sensitive labels, but it cannot recognize every instruction or secret.
Leave both switches off for projects with confidential labels.

Newly selected events and projects start quietly. AgentPane groups nearby
alerts and checks that each wait is still current before sending. Quiet hours
delay new waits until the next complete check after the quiet period.
A restart skips existing waits, including those held overnight. A missed
workspace update pauses dispatch until a complete update arrives.

A rate refusal can retry once after the [Slack wait interval](https://docs.slack.dev/apis/web-api/rate-limits/)
and another workspace check. If delivery is unknown, check the channel.
AgentPane does not automatically resend an uncertain message. Disable alerts
to stop future sends. A message already sent cannot be recalled here.

Use **Reconnect Slack** if Keychain access changes, then test the connection
and re-enable alerts. **Remove webhook** deletes the local copy. Revoke an
exposed URL in Slack and save a replacement.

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
