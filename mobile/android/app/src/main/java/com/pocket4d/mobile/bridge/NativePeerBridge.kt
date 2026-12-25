package com.pocket4d.mobile.bridge

/**
 * Direct JNI entry point to Rust `mobile/peer-client` (`libp4d_mobile_peer_client.so`).
 *
 * Package, class, and method signature must match:
 * `Java_com_pocket4d_mobile_bridge_NativePeerBridge_nativeInvoke`
 */
object NativePeerBridge {
    init {
        System.loadLibrary("p4d_mobile_peer_client")
    }

    external fun nativeInvoke(commandJson: String): String?
}
