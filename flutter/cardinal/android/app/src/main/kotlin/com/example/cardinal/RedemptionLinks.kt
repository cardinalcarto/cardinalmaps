package com.cardinalcarto.cardinal

import android.content.Intent
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel

/**
 * The sideload flavor's redemption links (`rc-…://…`, declared in its manifest only),
 * handed to Dart (`lib/premium/redemption.dart`) and kept from Flutter's router, which
 * has no page for them. The link the app was opened with waits until Dart asks for it.
 */
object RedemptionLinks {
    private var channel: MethodChannel? = null
    private var listening = false
    private var pending: String? = null

    fun attach(messenger: BinaryMessenger) {
        listening = false
        channel = MethodChannel(messenger, "cardinal/redemption").also {
            it.setMethodCallHandler { call, result ->
                if (call.method == "take") {
                    listening = true
                    result.success(pending)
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
        listening = false
    }

    /** Takes [intent]'s link if it's one of these, off the intent. */
    fun take(intent: Intent?) {
        val link = intent?.data ?: return
        if (link.scheme?.startsWith("rc-") != true) return
        intent.data = null
        val channel = channel
        if (listening && channel != null) {
            channel.invokeMethod("link", link.toString())
        } else {
            pending = link.toString()
        }
    }
}
