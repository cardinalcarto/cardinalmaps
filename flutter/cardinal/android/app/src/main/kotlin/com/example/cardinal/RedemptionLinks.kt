package com.cardinalcarto.cardinal

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel

/**
 * The sideload flavor's redemption links (`rc-…://…`, declared in its manifest only),
 * handed to Dart (`lib/premium/redemption.dart`) and kept from Flutter's router, which
 * has no page for them. Links that arrive before Dart asks for them wait, in order, as
 * long as the engine they arrived for.
 */
object RedemptionLinks {
    /** Where the sideload flavor's manifest names the links' scheme. */
    private const val SCHEME = "cardinal.redemptionScheme"

    private const val MAX_PENDING = 8

    private var channel: MethodChannel? = null
    private var listening = false
    private val pending = ArrayList<String>()

    fun attach(messenger: BinaryMessenger) {
        listening = false
        channel = MethodChannel(messenger, "cardinal/redemption").also {
            it.setMethodCallHandler { call, result ->
                if (call.method == "take") {
                    listening = true
                    result.success(ArrayList(pending))
                    pending.clear()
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
        // A link nothing took isn't for the next launch.
        pending.clear()
    }

    /** Takes [intent]'s link if it's one of these, off the intent. */
    fun take(context: Context, intent: Intent?) {
        val link = intent?.data ?: return
        val scheme = scheme(context) ?: return
        if (!scheme.equals(link.scheme, ignoreCase = true)) return
        intent.data = null
        // Reopened from Recents after the activity finished, Android hands back the
        // intent the task began with: a link that has had its turn.
        if (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0) return
        val channel = channel
        if (listening && channel != null) {
            channel.invokeMethod("link", link.toString())
        } else {
            // A few, not however many are sent to a build that never asks.
            if (pending.size >= MAX_PENDING) pending.removeAt(0)
            pending.add(link.toString())
        }
    }

    /** The links' scheme, as this build's manifest has it; null in a flavor without. */
    private fun scheme(context: Context): String? = try {
        context.packageManager
            .getApplicationInfo(context.packageName, PackageManager.GET_META_DATA)
            .metaData
            ?.getString(SCHEME)
            ?.takeIf { it.isNotEmpty() }
    } catch (e: PackageManager.NameNotFoundException) {
        null
    }
}
