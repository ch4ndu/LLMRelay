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

## Disconnect or recover

After Wi-Fi loss, reconnect to the same network and refresh. If the Mac
is asleep, wake it. Check local network permission and whether the router
isolates clients. A service restart requires enabling access and pairing
again. Check unresolved actions on the Mac before replacing the pairing.

Revoke the phone from Mac settings if it is lost. Disable access to stop
listening or change the selected projects and permissions. Forgetting a
Mac on the phone only clears local data. Revoke access on the Mac as well.

See [architecture](../docs/MOBILE_ARCHITECTURE.md) for data limits and
[rollout](../docs/MOBILE_MILESTONES.md) for later features.
