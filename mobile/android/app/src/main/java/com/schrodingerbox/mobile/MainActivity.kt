package com.schrodingerbox.mobile

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.material3.Surface
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.core.content.ContextCompat
import com.schrodingerbox.mobile.data.SbThemePreference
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
        if (savedInstanceState == null) {
            handleNavigationIntent(intent)
        }

        setContent {
            val themePref by viewModel.themePreference.collectAsState()
            val systemDark = isSystemInDarkTheme()
            val darkTheme = when (themePref) {
                SbThemePreference.SYSTEM -> systemDark
                SbThemePreference.DARK -> true
                SbThemePreference.LIGHT -> false
            }

            DisposableEffect(darkTheme) {
                val style = if (darkTheme) {
                    SystemBarStyle.dark(Color.TRANSPARENT)
                } else {
                    SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT)
                }
                enableEdgeToEdge(statusBarStyle = style, navigationBarStyle = style)
                onDispose {}
            }

            SbTheme(darkTheme = darkTheme) {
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
        val extraHost = intent.getStringExtra(SbNotificationHelper.EXTRA_HOST_ID)?.trim()
        val extraThread = intent.getStringExtra(SbNotificationHelper.EXTRA_THREAD_ID)?.trim()

        var uriHost: String? = null
        var uriThread: String? = null
        val data = intent.data
        if (data != null && data.scheme == "sb" && data.host == "remote") {
            val segs = data.pathSegments
            if (segs.size == 3 && segs[1] == "threads") {
                uriHost = segs[0]?.trim()
                uriThread = segs[2]?.trim()
            } else {
                // Reject malformed sb://remote URIs
                return
            }
        }

        // Security check: if both extras and URI are present, they must agree exactly
        if (!extraHost.isNullOrEmpty() && !uriHost.isNullOrEmpty() && extraHost != uriHost) return
        if (!extraThread.isNullOrEmpty() && !uriThread.isNullOrEmpty() && extraThread != uriThread) return

        val resolvedHost = extraHost?.takeIf { it.isNotEmpty() } ?: uriHost
        val resolvedThread = extraThread?.takeIf { it.isNotEmpty() } ?: uriThread

        if (!resolvedHost.isNullOrBlank() && !resolvedThread.isNullOrBlank()) {
            // Consume intent extras/data so rotation or re-delivery does not replay stale deep links
            intent.removeExtra(SbNotificationHelper.EXTRA_HOST_ID)
            intent.removeExtra(SbNotificationHelper.EXTRA_THREAD_ID)
            intent.data = null
            viewModel.openDeepLink(hostId = resolvedHost, threadId = resolvedThread)
        }
    }
}
