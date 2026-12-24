# AgentPane for Android and iPhone

Use one awake Mac and one phone on the same private network. The Mac runs
the agents with its existing CLI setup. Keep the AgentPane service running.
You can close the Mac window. The phone needs no provider account.

## Build from source

Open this directory as a standalone Gradle project. Use JDK 21, Android SDK
37 and the checked-in Gradle 9.7.1 wrapper. Android targets API 36 and
requires API 26 or later. For iPhone use macOS with Xcode and the iOS SDK.
The deployment target is iOS 16. The Xcode project builds the shared
framework using Gradle. Set JAVA_HOME and ANDROID_HOME for both build tools.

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

## Connect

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

- Review the Manager and the current question before sending guidance.
  Sending may use provider credits. A queued message can still be waiting
  for delivery. Edit or cancel only while the app offers those actions.
  Queued phone guidance is cancelled when the Manager is replaced.
  Only recognized short questions such as “Should I continue?” can be
  answered directly. Open the Mac for other reports.
- Check the role, command and whether it affects the original folder
  or a separate copy before confirming **Allow once**
  or **Deny**. This decision cannot create a permanent rule. Use the Mac
  for terminal prompts, unsupported actions and questions from other roles.
- If an answer is uncertain, check its status and the Mac before doing
  anything again. A recorded decision does not prove the tool ran.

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
  Output is separate and can contain secrets despite filtering.
- **Conversation** uses the Mac's current Claude Code account. Review
  the full text before sending. Continuing sends previous turns again.
  Start over after six exchanges or an interruption. The supported build
  is Claude Code 2.1.357 on Apple silicon. The executable must match
  the pinned build. Local restrictions can prevent sign-in or execution.
  Account changes, provider costs and loss of history are possible.
- **Manage work** can save an idea on the phone without sending it.
  Reconnect to create a draft with a saved configuration. Starting an
  eligible task requires a separate review and confirmation. Schedules
  create drafts and begin paused. Pausing automatic starts leaves running
  work and explicit starts alone. A task pause waits for a role boundary.
  Use the Mac for unsupported recovery or missing usage details.
- **Delivery** requires review plus the relevant publish or merge grant.
  On the Mac, use a standard checkout with a matching GitHub origin and
  an authenticated GitHub CLI. Select a normally accepted, independently
  verified isolated TRIP result. The original checkout and default branch
  must still match its base. The saved manifest must cover the base and
  fit within 256 entries and 4 MiB. Only small text results qualify, up to
  16 changed files and 32 KiB of encoded changes including paths, before
  and after content and JSON overhead. Check the account,
  destination, checks and changes before each remote action. Create the
  branch, publish one accepted commit and open the pull request separately.
  Review on GitHub. Phone merge requires exactly the GitHub `WRITE` role,
  approval, a clean PR with green checks and a separate confirmation.
  Accounts with `MAINTAIN` or `ADMIN` can publish but must merge elsewhere.
  The target can still move after the final
  check. After an uncertain result use **Check outcome** on the Mac.
  If the result cannot be confirmed, the repository stays blocked.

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
For direct iPhone Wi-Fi, disconnect the IPv4 VPN. If a listener disappears,
stop and enable access again and repeat pairing.

## Disconnect or recover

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

Use a test project on an awake Mac. Repeat the [pairing and recovery
checks](../docs/MOBILE_ARCHITECTURE.md#qualification) on each phone.
Start with monitoring and confirm actions are absent. Then test each
grant separately and verify the result on the Mac.

1. Send guidance, switch Managers and race a one-time decision from the
   Mac. Check pending outcomes across loss of Wi-Fi and a service restart.
2. Mark activity reviewed, generate a new wait and check quiet hours,
   denied alerts, widget expiry and opening the correct project after unlock.
3. Inspect a long diff on a narrow and wide display, comment on a line
   and check that replacing the result invalidates the old confirmation.
4. With provider spending authorized, try a new conversation, continue
   and interrupt it. Verify no task received the conversation.
5. Save an offline idea, reconnect, draft, start and pause an eligible
   task. Confirm a schedule creates only a draft.
6. Only on an authorized disposable repository, check each delivery step
   and confirm that an unapproved PR or changed head blocks merge.
7. Switch to Tailscale while a receipt is pending. Verify that a wrong
   peer fails, the request never repeats and revocation ends both routes.

See the [rollout](../docs/MOBILE_MILESTONES.md) for the milestone order.
