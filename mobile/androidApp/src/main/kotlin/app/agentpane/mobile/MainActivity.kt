package app.agentpane.mobile

import android.Manifest
import android.content.Intent
import android.os.Bundle
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts

class MainActivity : ComponentActivity() {
    private val permission = registerForActivityResult(ActivityResultContracts.RequestPermission()) {
        platform.alertPermissionResult()
    }
    private val platform: AndroidPlatform by lazy {
        AndroidPlatform(this) { permission.launch(Manifest.permission.POST_NOTIFICATIONS) }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        if (savedInstanceState == null) handleInboxTap(intent)
        setContent { AgentPane(platform) }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleInboxTap(intent)
    }

    private fun handleInboxTap(intent: Intent) {
        if (intent.action == OPEN_INBOX) platform.openInbox()
    }

    override fun onResume() {
        super.onResume()
        platform.setForeground(true)
        platform.refreshAlerts()
    }

    override fun onPause() {
        platform.stopAlertRefresh()
        platform.setForeground(false)
        super.onPause()
    }
}
