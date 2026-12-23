package com.schrodingerbox.mobile

import android.app.Application
import com.schrodingerbox.mobile.data.HostStore
import com.schrodingerbox.mobile.service.SbNotificationHelper

class SbApplication : Application() {
    lateinit var hostStore: HostStore
        private set

    override fun onCreate() {
        super.onCreate()
        hostStore = HostStore(this)
        SbNotificationHelper.ensureChannels(this)
    }
}
