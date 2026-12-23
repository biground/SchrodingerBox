package com.schrodingerbox.mobile.bridge

/**
 * Direct JNI entry point to Rust `mobile/peer-client` (`libsb_mobile_peer_client.so`).
 *
 * Package, class, and method signature must match:
 * `Java_com_schrodingerbox_mobile_bridge_NativePeerBridge_nativeInvoke`
 */
object NativePeerBridge {
    init {
        System.loadLibrary("sb_mobile_peer_client")
    }

    external fun nativeInvoke(commandJson: String): String?
}
