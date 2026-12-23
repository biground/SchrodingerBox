package com.schrodingerbox.mobile

import android.app.Application
import com.schrodingerbox.mobile.data.HostStore
import com.schrodingerbox.mobile.data.RemoteFileTransfer
import com.schrodingerbox.mobile.service.SbNotificationHelper
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch

class SbApplication : Application() {
    lateinit var hostStore: HostStore
        private set

    private val appScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    override fun onCreate() {
        super.onCreate()
        hostStore = HostStore(this)
        SbNotificationHelper.ensureChannels(this)
        appScope.launch {
            RemoteFileTransfer.cleanupStaleCaches(this@SbApplication)
        }
    }
}
