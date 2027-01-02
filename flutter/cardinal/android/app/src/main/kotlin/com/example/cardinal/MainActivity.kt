package com.cardinalcarto.cardinal

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.JSONMethodCodec
import io.flutter.plugin.common.MethodChannel

/**
 * The app on the phone's screen. It shows the app's one engine ([AppEngine]), which a
 * car's screen may have started first and may keep after this is gone.
 */
class MainActivity : FlutterActivity() {
    /** Whether the engine had its restored state before this activity was made. */
    private var alreadyRestored = false
    private var creating = false

    override fun onCreate(savedInstanceState: Bundle?) {
        NavigationIntents.take(intent, restored = savedInstanceState != null)
        val link = takePrivateLink(intent)
        creating = true
        // Before Flutter reads the intent for a page to open. Not when recreated.
        if (savedInstanceState == null) RedemptionLinks.take(this, intent)
        super.onCreate(savedInstanceState)
        creating = false
        AppEngine.markRestored()
        AppEngine.documentPicker?.activityCreated(this, savedInstanceState)
        // Not when recreated, whose intent was taken the first time.
        if (savedInstanceState == null) {
            takeOpen(intent)
            // AppEngine starts Dart itself, so FlutterActivity doesn't set an initial
            // route. Deliver the first link as Flutter does for onNewIntent below.
            if (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY == 0) {
                link?.let { deliverPrivateLink(it) }
                intent.data?.takeIf { it.isShareLink() }
                    ?.let { flutterEngine?.navigationChannel?.pushRouteInformation(it.toString()) }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        NavigationIntents.take(intent)
        val link = takePrivateLink(intent)
        RedemptionLinks.take(this, intent)
        super.onNewIntent(intent)
        link?.let { deliverPrivateLink(it) }
        takeOpen(intent)
    }

    private fun Uri.isShareLink() = scheme == "https" &&
        (host == "cardinal.place" || host == "open.cardinal.place")

    // NavigationChannel.pushRouteInformation logs the complete location at verbose
    // level. Take the link before FlutterActivity sees it and use the same wire
    // format directly, so invitations, voice keys, addresses and pins stay out of that logger.
    private fun takePrivateLink(intent: Intent): String? {
        val uri = intent.data ?: return null
        val path = uri.path ?: return null
        if (!uri.isShareLink()) return null
        if (!path.startsWith("/map/") && !path.startsWith("/voice/") &&
            !path.startsWith("/address/") && !path.startsWith("/pin/")) return null
        intent.data = null
        return uri.toString()
    }

    private fun deliverPrivateLink(link: String) {
        val messenger = flutterEngine?.dartExecutor?.binaryMessenger ?: return
        MethodChannel(messenger, "flutter/navigation", JSONMethodCodec.INSTANCE)
            .invokeMethod("pushRouteInformation", mapOf("location" to link))
    }

    /**
     * Tells Dart what a tapped notification opens past the app, if it says
     * ([NavigationService.EXTRA_OPEN]), once.
     */
    private fun takeOpen(intent: Intent?) {
        val open = intent?.getStringExtra(NavigationService.EXTRA_OPEN) ?: return
        intent.removeExtra(NavigationService.EXTRA_OPEN)
        AppEngine.navigation?.open(open)
    }

    override fun provideFlutterEngine(context: Context): FlutterEngine {
        alreadyRestored = AppEngine.restored
        return AppEngine.get(context).also { AppEngine.attach(this) }
    }

    /**
     * The app's state is saved as ever, and restored into an engine that's new or was
     * waiting for it. An engine that's already showing the app, as when a car or a trip
     * kept it while the phone's screen was closed, is left as it is: restoring into it
     * would rebuild its pages.
     */
    override fun shouldRestoreAndSaveState(): Boolean =
        !(creating && alreadyRestored) && super.shouldRestoreAndSaveState()

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        AppEngine.documentPicker?.saveRequest(this, outState)
    }

    override fun onDestroy() {
        super.onDestroy()
        // After the activity has let go of the engine, which this may end.
        AppEngine.detach(this)
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        when (requestCode) {
            DocumentPicker.VOICE, DocumentPicker.SAVED_PLACES ->
                AppEngine.documentPicker?.picked(this, requestCode, resultCode, data?.data)
            else -> super.onActivityResult(requestCode, resultCode, data)
        }
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        AppEngine.navigation?.onRequestPermissionsResult(requestCode, grantResults)
        AppEngine.voiceRecorder?.onRequestPermissionsResult(requestCode, grantResults)
    }
}
