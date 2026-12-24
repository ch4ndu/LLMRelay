package app.agentpane.mobile

import androidx.compose.ui.window.ComposeUIViewController
import platform.UIKit.UIViewController

fun mainViewController(platform: IosPlatform): UIViewController =
    ComposeUIViewController { AgentPane(platform) }
