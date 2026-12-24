package app.agentpane.mobile

import android.os.Bundle
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent

class MainActivity : ComponentActivity() {
    private val platform by lazy { AndroidPlatform(this) }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        setContent { AgentPane(platform) }
    }

    override fun onResume() {
        super.onResume()
        platform.setForeground(true)
    }

    override fun onPause() {
        platform.setForeground(false)
        super.onPause()
    }
}
