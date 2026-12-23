package com.schrodingerbox.mobile

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.material3.Surface
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.core.content.ContextCompat
import com.schrodingerbox.mobile.service.SbNotificationHelper
import com.schrodingerbox.mobile.service.SbRelayForegroundService
import com.schrodingerbox.mobile.ui.HomeScreen
import com.schrodingerbox.mobile.ui.PairingScreen
import com.schrodingerbox.mobile.ui.SbToastOverlay
import com.schrodingerbox.mobile.ui.ThreadDetailScreen
import com.schrodingerbox.mobile.ui.theme.SbTheme

class MainActivity : ComponentActivity() {
    private val viewModel: SbViewModel by viewModels()

    private val notificationPermissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { granted ->
        val app = application as SbApplication
        if (granted && app.hostStore.currentHosts().isNotEmpty()) {
            SbRelayForegroundService.startOrSync(this)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        requestNotificationPermissionIfNeeded()
        handleNavigationIntent(intent)

        setContent {
            SbTheme {
                Surface(modifier = Modifier.fillMaxSize()) {
                    val route by viewModel.route.collectAsState()
                    val toast by viewModel.toast.collectAsState()
                    Box(modifier = Modifier.fillMaxSize()) {
                        when (route) {
                            SbRoute.Home -> HomeScreen(viewModel)
                            SbRoute.Pairing -> PairingScreen(viewModel)
                            is SbRoute.ThreadDetail -> ThreadDetailScreen(viewModel)
                        }
                        Box(modifier = Modifier.statusBarsPadding()) {
                            SbToastOverlay(
                                toast = toast,
                                onDismiss = { viewModel.dismissToast(it) },
                            )
                        }
                    }
                }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleNavigationIntent(intent)
    }

    private fun requestNotificationPermissionIfNeeded() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        val granted = ContextCompat.checkSelfPermission(
            this,
            Manifest.permission.POST_NOTIFICATIONS,
        ) == PackageManager.PERMISSION_GRANTED
        if (!granted) {
            notificationPermissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
    }

    private fun handleNavigationIntent(intent: Intent?) {
        if (intent == null) return
        var hostId = intent.getStringExtra(SbNotificationHelper.EXTRA_HOST_ID)
        var threadId = intent.getStringExtra(SbNotificationHelper.EXTRA_THREAD_ID)

        // Also parse deep link URI: sb://remote/<host_id>/threads/<thread_id>
        if (hostId.isNullOrBlank() || threadId.isNullOrBlank()) {
            val data = intent.data
            if (data != null && data.scheme == "sb" && data.host == "remote") {
                val segs = data.pathSegments
                if (segs.size >= 3 && segs[1] == "threads") {
                    hostId = segs[0]
                    threadId = segs[2]
                }
            }
        }

        if (!hostId.isNullOrBlank() && !threadId.isNullOrBlank()) {
            viewModel.openDeepLink(hostId = hostId, threadId = threadId)
        }
    }
}
