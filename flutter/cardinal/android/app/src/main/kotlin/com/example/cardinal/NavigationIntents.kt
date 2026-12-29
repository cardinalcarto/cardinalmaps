package com.cardinalcarto.cardinal

import android.content.Intent
import androidx.car.app.CarContext
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel

/** Both the phone and a projected session understand the same geo destinations. */
internal fun Intent.navigationUri(): String? {
    if (action != CarContext.ACTION_NAVIGATE && action != "android.intent.action.NAVIGATE") return null
    return data?.takeIf { it.scheme == "geo" }?.toString()
}

/**
 * Phone requests use the same channel as MapRequests.swift. Keep just the
 * newest destination until Dart has restored the router and called ready.
 * A car session has its own screen and goes through CarBridge instead.
 */
internal object NavigationIntents {
    private var channel: MethodChannel? = null
    private var ready = false
    private var pending: Map<String, String>? = null

    fun attach(messenger: BinaryMessenger) {
        channel = MethodChannel(messenger, "cardinal/maps").also { channel ->
            channel.setMethodCallHandler { call, result ->
                if (call.method == "ready") {
                    ready = true
                    result.success(listOfNotNull(pending))
                    pending = null
                } else {
                    result.notImplemented()
                }
            }
        }
    }

    fun detach() {
        channel?.setMethodCallHandler(null)
        channel = null
        ready = false
        pending = null
    }

    /** Consume before FlutterActivity can treat a destination as a route and log it. */
    fun take(intent: Intent, restored: Boolean = false) {
        val uri = intent.navigationUri() ?: return
        intent.data = null
        if (restored || intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0) return
        val request = mapOf("type" to "navigate", "url" to uri)
        if (ready) channel?.invokeMethod("request", request) else pending = request
    }
}
