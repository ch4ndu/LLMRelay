# Argus Prime for Android and iPhone

Use one awake Mac and one phone on the same private network. The Mac runs
the agents with its existing CLI setup. Keep the AgentPane service running.
You can close the Mac window. The phone needs no provider account.

## Appearance

Open **Settings** to see **Appearance**. Choose **Jade** (the default),
**Vermilion** or **Periwinkle**. Your phone remembers its own choice and
follows the system light or dark mode. You can change colors offline or
before pairing.

If you see **Icon pending**, finish your edit first. On the **Mac** tab
or the empty pairing screen, wait for other work to finish. Open
**Settings** and choose **Apply icon**. You can also use this to clear
duplicate icons after an interrupted change. The app never applies a
pending icon automatically.

Your iPhone may show a notice. On Android, the launcher can tint the
icon, take time to update or require you to pin the shortcut again.
If icon changes are unavailable, the selected colors still apply.

## Build from source

The Mac package includes this guide. To build the phone apps, open
`mobile/` in the source checkout as a standalone Gradle project. Use JDK 21
for the shared Kotlin toolchain and Android SDK 37. The Gradle 9.7.1 wrapper
selects JDK 25 for the daemon. For an offline build, have both JDKs installed.
Android targets API 36 and requires API 26 or later. For iPhone use macOS
with Xcode and the iOS SDK. The deployment target is iOS 16. The Xcode
project builds the shared framework using Gradle. Set JAVA_HOME and
ANDROID_HOME for both build tools.

```sh
cd mobile
./gradlew :shared:testAndroidHostTest :androidApp:assembleDebug
./gradlew :shared:linkDebugFrameworkIosArm64
xcodebuild -project iosApp/AgentPane.xcodeproj -scheme AgentPane \
  -configuration Debug -destination generic/platform=iOS \
  CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO build
```

These checks produce a debug APK and an unsigned iPhone build. To install
an iPhone build, configure a signing team in Xcode. Build the Mac app and
service separately using the [repository instructions](../docs/BUILDING.md).

For local Android testing, select `devRelease` in Android Studio or run
`./gradlew :androidApp:assembleDevRelease` from `mobile/`. Both `release` and
`devRelease` use R8 to shrink, optimize and obfuscate code and shrink resources.
Only `devRelease` signs the optimized APK with your local debug key.

## Connect

This Mac build uses schema 6. If your data is from an older schema,
choose **Start fresh…** and **Keep old data** on the Mac to use a new
empty folder before pairing. See [retained data](../docs/OPERATIONS.md#start-fresh-and-retained-data).

1. On the Mac, open **Settings → Mobile access**. Select a private network
   interface, an available port and the projects the phone may see. Start
   with monitoring only. Enable guidance or permission decisions separately
   if needed.
2. Enable access and start pairing. Scan the QR on the phone or transfer
   the complete single-use offer privately. Tap **Request pairing**.
   Treat the code like a password.
   Use manual entry if the camera or scanner is unavailable. Allow local
   network access when prompted.
3. Check that the six digits on the phone and Mac match. Approve that phone
   on the Mac only when they agree. If the offer expires, request another.
4. Open **Queue** to choose a task or **Needs you** to review waits.
   Check the last update before acting. Keep the phone app open for updates.

## When a task needs you

- **Fresh plan** on the Mac returns the draft to the queue. The previous
  attempt stays in history. Start the replacement on the Mac. A new approval
  appears only when that attempt reaches a decision.
- Stay near the Mac during **Check team** and **Check work access**. Even
  requests to read role context, submit a report or run a supported command
  during setup require the Mac. **Queue** and **Needs you** show the shared
  project's progress separately from the task count.
- Review the Manager and the current question before sending guidance.
  Sending may use provider credits. A queued message can still be waiting
  for delivery. Edit or cancel only while the app offers those actions.
  Queued phone guidance is cancelled when the Manager is replaced.
  Only recognized short questions such as “Should I continue?” can be
  answered directly. **Reply to Manager** is available for a supported
  structured Codex Manager waiting on the same question in a separate copy.
  Only **Acknowledged** confirms the Manager acknowledged your answer.
  If you see **View guidance status**, check for an earlier answer and
  use Watch on the Mac for terminal input or other reports.
- Check the role, command and whether it affects the original folder
  or a separate copy before confirming **Allow once**
  or **Deny**. This decision cannot create a permanent rule. Use the Mac
  for terminal prompts, unsupported actions and questions from other roles.
- If an answer is uncertain, check its status and the Mac before doing
  anything again. **Decision saved on the Mac** means your choice was
  recorded. Delivery can still be unknown. Even confirmed delivery
  leaves the command outcome open. If guidance was changed or replaced,
  check the original message on the Mac. Removing a reminder from your
  phone does not send or cancel anything.

## Choose what to share

Enable only the features you need in **Mobile access**. Stop access to
change permissions and pair again. From **Queue** or **Needs you**, choose
a project feature and select the project if prompted. Open a task for
task-specific actions.

- **Inbox** requires history. Use **Mark reviewed** after catching up.
  To compare after renewal, use **Pair again** on the phone, keep the
  markers and explicitly compare after reconnecting. Gaps indicate an
  incomplete comparison. Enable alerts per project and set quiet hours.
  Previews can reveal counts. OS scheduling, lock state and connectivity
  can delay alerts. Open the app for a current reading.
- **Inspect work** lets you review saved reports, checks and diffs.
  Search or switch views to inspect a large change. Line feedback needs
  both review and comment access. Comments stay with the saved work.
  For tasks started with selected staged or working edits, review the
  diff on the Mac. Phone diffs and line comments are unavailable for them.
  Output is separate and can contain secrets despite filtering.
- **Watch** follows the current role every six seconds while open in the
  foreground. A gap can mean output was filtered or older text rolled off.
  Pausing the view leaves the role running.
- **Conversation** uses the Mac's current Claude Code account. Review
  the model, effort and full text before sending. The phone uses its own
  Opus 5.6 High setting. Changing a desktop chat does not change it.
  Continuing sends previous turns again.
  Start over after six exchanges or an interruption. On Apple silicon,
  the Mac checks the executable against the pinned Claude Code 2.1.357
  and 2.1.358 builds and the current signed policy. Local restrictions
  can prevent sign-in or execution.
  Account changes, provider costs and loss of history are possible.
  If delivery is uncertain, choose **Check request status**. Claude may
  have received the earlier message. If the Mac cannot confirm the request,
  reconnect and check again. Once the Mac verifies the worker stopped and
  the check confirms the original outcome is still unknown, choose
  **I understand. Prepare a new conversation**. Enter a new
  message, choose **Review new conversation**, then **Start new and send**.
  The old request stays uncertain. Never resend it to test the connection.
  If the Mac cannot verify exit, check Chat there.
- **Manage work** can save an idea on the phone without sending it.
  Reconnect to create a draft with a saved configuration. Before you
  select **Queue task**, check the starting branch, current commit and
  task branch. If the branch moves before confirmation, review it again.
  After queuing, the branch can advance until the Mac reserves the worktree.
  Use the Mac for returned drafts, selected edits, setup, original-folder
  tasks and Full access. The phone shows places in use in this project
  and its limit. Other projects share the app limit. Change both limits
  on the Mac in **Settings → Task limits**. Schedules
  create drafts and begin paused. Pausing automatic starts leaves running
  work and explicit starts alone. A task pause waits for a role boundary.
  Use the Mac for recovery or missing usage details.

If setup stops before the worktree exists, open **Project settings → Workspaces**
on the Mac. **Check workspace and retry** checks the saved branch and commit
again. If a worktree that already owned the task branch goes missing, the
task stays on hold. Check the existing branch and recover the missing work
before continuing.

### Deliver a reviewed task

On the Mac, sign in to the GitHub CLI and select the repository for
delivery. In **Mobile access**, enable **Inspect reports, checks and
saved changes** plus **Push commits and open or update pull requests** or
**Merge approved pull requests**. Open **Delivery** on a normally
accepted, verified TRIP task in a separate worktree. If you selected
staged or working edits when starting the task, review and publish that
work on the Mac.

1. Choose **Check publication**. Verify the GitHub account, repository
   visibility, task branch, target and checks. Read the combined diff and
   each outgoing commit. A file deleted in a later commit can still be
   published in an earlier one.
2. Confirm **Push commits**. Choose **Check publication** again, review the
   title and description and confirm **Open pull request**. After rework,
   review the new commits and confirm **Update pull request**.
3. Review the pull request on GitHub. Choose **Check merge** on the phone.
   Confirm **Merge pull request** to send your approval to the Mac.
   The Mac rechecks the pull request and asks GitHub to merge the reviewed
   commit using the Mac's signed-in GitHub CLI. Keep the Mac awake and
   connected. The phone needs no GitHub credentials.

For a merge requested from a phone, Argus Prime requires the Mac's GitHub
account to have exactly the `WRITE` role, a clean and approved pull request
and green checks. With `MAINTAIN` or `ADMIN`, you can still request
publication from the phone. Review merge eligibility directly on the Mac.
The target can move after the last check.

After 90 seconds of preparation, finish on the Mac. A faster review gives
you part of its three minutes to confirm. The Mac saves time to fetch and
check the history again. Waiting never publishes or merges. If the Mac
refuses the request, finish there. Dismissing the notice sends nothing.
A phone review requires a stable base, no pre-push hook,
a saved manifest within 256 entries and 4 MiB, and up to 16 ordinary
text paths. All commits and the combined diff must fit 32 KiB of encoded
changes, counting identical file contents once.

If an outcome is uncertain, check the original request. Refresh GitHub in
the Mac delivery view with **Refresh pull request** and **Check PR outcome**
when available. Then use **Mobile access → Check outcome**.
Until the Mac resolves the request, it holds further publication and
worktree cleanup for that repository. Backups also wait for the result.
Older branch and commit operations still support outcome checks. Finish
those publications on the Mac.

### Widgets

Add the widget through the phone's widget picker. Counts expire after
30 minutes. The default iPhone widget opens the app. To share counts,
provision the same App Group for both targets, set `INBOX_APP_GROUP`
to its identifier and set `CODE_SIGN_ENTITLEMENTS` to
`AgentPane/AgentPane.entitlements` and
`AttentionWidget/AttentionWidget.entitlements` respectively. Sign both
targets. Tapping an alert or widget requests a fresh inbox read.

### Optional Tailscale access

After the local trial, connect both devices to Tailscale and allow the
phone to reach the Mac on the chosen port. Check the two IPv4 addresses in
Tailscale. Stop mobile access, keep a LAN interface selected and choose the
Mac's tunnel address. Enter the phone's tunnel address. Enable access and
verify both listeners before pairing. Choose Tailscale before requesting
pairing or on the phone's **Mac** screen. There is no automatic fallback.
For direct iPhone Wi-Fi, disconnect the IPv4 VPN. If one listener stops,
you can select the other active route. To restore a stopped listener,
stop and enable access again and repeat pairing.

## Disconnect or recover

If a reply goes missing, open **Mac** on the phone and choose **Check
request status** for the original request. This checks the saved ID without
sending the action again. If the Mac confirms a change but the task list
cannot refresh, reconnect and refresh before acting on the task.

If the Mac reports that access is busy just after **Stop mobile access**,
wait for the listener to finish closing and choose **Refresh**. Check the
current settings before enabling access again.

If **Mobile access** says **BLOCKED**, choose **Refresh**. Check Local
Network permission, the selected interface and address, port and shared
projects. Compare the active listeners with the available networks. A
network can return after a listener stops. Its presence now cannot tell
you why access stopped. If access ended, enable it explicitly and pair
again with a fresh QR code or manual offer.

After Wi-Fi loss, reconnect to the same network and refresh. If the Mac
is asleep, wake it. Check local network permission and whether the router
isolates clients. A service restart requires enabling access and pairing
again. Check unresolved actions on the Mac before replacing the pairing.

Revoke the phone from Mac settings if it is lost. Disable access to stop
listening or change the selected projects and permissions. Forgetting a
Mac on the phone only clears local data. Revoke access on the Mac as well.

Mac revocation stops further host access. It cannot remotely erase a phone
that is offline. If protected storage fails while the phone records a
revocation, unlock it and retry before closing the app. The running app
blocks that grant and retries removal. If the process ends first, an older
encrypted record can still expose saved ideas offline after restart. Keep
the phone locked and confirm local removal when storage works again.

## Joint trial on Android and iPhone

Physical phone validation and paid setup comparisons remain owner checks.
Use a test project on an awake Mac. Repeat the [pairing and recovery
checks](../docs/MOBILE_ARCHITECTURE.md#qualification) on each phone.
Start with monitoring and confirm actions are absent. Then test each
grant separately and verify the result on the Mac.

1. Send guidance, switch Managers and race a one-time decision from the
   Mac. Interrupt Wi-Fi after sending. Reconnect and check the original ID.
   Verify one action on the Mac and current task details on the phone.
   Restart the service with a request unresolved. Verify that the phone
   directs you to the Mac for the original outcome after pairing again.
2. Mark activity reviewed, generate a new wait and check quiet hours,
   denied alerts, widget expiry and opening the correct project after unlock.
3. Inspect a long diff on a narrow and wide display, comment on a line
   and check that replacing the result invalidates the old confirmation.
4. With provider spending authorized, try a new conversation, continue
   and interrupt it. A failed status check must leave the reminder in place
   and prevent preparing a new message. Verify no task received the conversation.
5. Save an offline idea, reconnect and draft a task. Advance its starting
   branch before confirmation and check that a fresh review is required.
   Start and pause an eligible task. Confirm a schedule creates only a draft.
6. On an authorized disposable repository, include a reverted edit and
   verify that both commits are visible. Confirm push, open and update
   separately. Check that a large change requires the Mac and that an
   unapproved pull request or changed head blocks merge.
7. Switch to Tailscale while a receipt is pending. Verify that a wrong
   peer fails and the request never repeats. Lose the LAN listener and check
   the tunnel still works. Lose the final listener and check that the old
   grant stops working. Pair again and verify revocation ends phone access
   on both routes.

See [mobile qualification](../docs/MOBILE_ARCHITECTURE.md#qualification) for the rollout order and trust checks.
