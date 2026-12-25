package com.pocket4d.mobile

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
import androidx.compose.material3.Surface
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.core.content.ContextCompat
import com.pocket4d.mobile.data.P4dThemePreference
import com.pocket4d.mobile.service.P4dNotificationHelper
import com.pocket4d.mobile.service.P4dRelayForegroundService
import com.pocket4d.mobile.ui.HomeScreen
import com.pocket4d.mobile.ui.PairingScreen
import com.pocket4d.mobile.ui.P4dToastOverlay
import com.pocket4d.mobile.ui.ThreadDetailScreen
import com.pocket4d.mobile.ui.theme.P4dTheme

class MainActivity : ComponentActivity() {
    private val viewModel: P4dViewModel by viewModels()

    private val notificationPermissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { granted ->
        val app = application as P4dApplication
        if (granted && app.hostStore.currentHosts().isNotEmpty()) {
            P4dRelayForegroundService.startOrSync(this)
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
                P4dThemePreference.SYSTEM -> systemDark
                P4dThemePreference.DARK -> true
                P4dThemePreference.LIGHT -> false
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

            P4dTheme(darkTheme = darkTheme) {
                Surface(modifier = Modifier.fillMaxSize()) {
                    val route by viewModel.route.collectAsState()
                    val toast by viewModel.toast.collectAsState()
                    Box(modifier = Modifier.fillMaxSize()) {
                        when (route) {
                            P4dRoute.Home -> HomeScreen(viewModel)
                            P4dRoute.Pairing -> PairingScreen(viewModel)
                            is P4dRoute.ThreadDetail -> ThreadDetailScreen(viewModel)
                        }
                        // P2-R1-12: Bottom floating toast anchored at 74dp matching demo `.toast`
                        Box(
                            modifier = Modifier
                                .align(Alignment.BottomCenter),
                        ) {
                            P4dToastOverlay(
                                toast = toast,
                                onDismiss = { viewModel.dismissToast(it) },
                            )
                        }
                    }
                }
            }
        }
    }

    override fun onResume() {
        super.onResume()
        // P1-R1-09: Re-calibrate active views & subscriptions when returning to foreground
        viewModel.onAppForegrounded()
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

    /**
     * Strict exported Activity deep-link validator (`P1-R1-17` / `P2-R2-03`):
     * - Requires an exact `p4d://remote/<host_id>/threads/<thread_id>` (or legacy `sb://remote/...`)
     *   URI matching server `validate_opaque_remote_id` (`crates/core/src/peer/policy.rs`): rejects
     *   `:`, leading `.`/`~`, `..`, slashes, percent-encoded slashes, query/fragment, extras-only
     *   intents, and mismatches.
     * - Consumes validated intent so rotation/re-delivery never replays stale navigation.
     */
    private fun handleNavigationIntent(intent: Intent?) {
        if (intent == null) return
        val data = intent.data ?: return
        if (data.scheme != "p4d" && data.scheme != "sb") return
        if (data.encodedAuthority != "remote") return
        if (!data.encodedQuery.isNullOrEmpty() || !data.fragment.isNullOrEmpty()) return

        val encodedPath = data.encodedPath.orEmpty()
        if (encodedPath.contains("//") ||
            encodedPath.contains("%2f", ignoreCase = true) ||
            encodedPath.contains("%5c", ignoreCase = true)
        ) {
            return
        }

        val segs = data.pathSegments
        if (segs == null || segs.size != 3 || segs[1] != "threads") return

        val uriHost = segs[0]?.trim().orEmpty()
        val uriThread = segs[2]?.trim().orEmpty()
        if (!isValidOpaqueRemoteId(uriHost) || !isValidOpaqueRemoteId(uriThread)) return

        val extraHost = (
            intent.getStringExtra(P4dNotificationHelper.EXTRA_HOST_ID)
                ?: intent.getStringExtra(P4dNotificationHelper.LEGACY_EXTRA_HOST_ID)
            )?.trim()
        val extraThread = (
            intent.getStringExtra(P4dNotificationHelper.EXTRA_THREAD_ID)
                ?: intent.getStringExtra(P4dNotificationHelper.LEGACY_EXTRA_THREAD_ID)
            )?.trim()
        if (!extraHost.isNullOrEmpty() && extraHost != uriHost) return
        if (!extraThread.isNullOrEmpty() && extraThread != uriThread) return

        // P1-R3-08 / P1-R4-06: Carry ONLY strictly validated opaque interaction_id; never allow
        // untrusted external intent extras to dictate internal notification slot cancellation!
        val rawInteractionId = (
            intent.getStringExtra(P4dNotificationHelper.EXTRA_INTERACTION_ID)
                ?: intent.getStringExtra(P4dNotificationHelper.LEGACY_EXTRA_INTERACTION_ID)
            )?.trim()
        val targetInteractionId = rawInteractionId
            ?.takeIf { it.isNotEmpty() && isValidOpaqueRemoteId(it) }

        // Consume validated intent before navigating
        intent.removeExtra(P4dNotificationHelper.EXTRA_HOST_ID)
        intent.removeExtra(P4dNotificationHelper.EXTRA_THREAD_ID)
        intent.removeExtra(P4dNotificationHelper.EXTRA_INTERACTION_ID)
        intent.removeExtra(P4dNotificationHelper.LEGACY_EXTRA_HOST_ID)
        intent.removeExtra(P4dNotificationHelper.LEGACY_EXTRA_THREAD_ID)
        intent.removeExtra(P4dNotificationHelper.LEGACY_EXTRA_INTERACTION_ID)
        intent.data = null
        viewModel.openDeepLink(
            hostId = uriHost,
            threadId = uriThread,
            targetInteractionId = targetInteractionId,
        )
    }

    private fun isValidOpaqueRemoteId(raw: String): Boolean {
        if (raw.isEmpty() || raw.length > 128) return false
        if (raw.startsWith('.') || raw.startsWith('~')) return false
        if (raw.contains("..") || raw.contains(':') || raw.contains('/') || raw.contains('\\')) return false
        return OPAQUE_ID_REGEX.matches(raw)
    }

    companion object {
        private val OPAQUE_ID_REGEX = Regex("^[A-Za-z0-9_@-][A-Za-z0-9._@-]{0,127}$")
    }
}
