package com.cardinalcarto.cardinal

import android.content.Context
import android.content.Intent
import android.os.Bundle
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine

/**
 * The app on the phone's screen. It shows the app's one engine ([AppEngine]), which a
 * car's screen may have started first and may keep after this is gone.
 */
class MainActivity : FlutterActivity() {
    /** Whether the engine had its restored state before this activity was made. */
    private var alreadyRestored = false
    private var creating = false

    override fun onCreate(savedInstanceState: Bundle?) {
        creating = true
        // Before Flutter reads the intent for a page to open. Not when recreated.
        if (savedInstanceState == null) RedemptionLinks.take(this, intent)
        super.onCreate(savedInstanceState)
        creating = false
        AppEngine.markRestored()
        // Not when recreated, whose intent was taken the first time.
        if (savedInstanceState == null) takeOpen(intent)
    }

    override fun onNewIntent(intent: Intent) {
        RedemptionLinks.take(this, intent)
        super.onNewIntent(intent)
        takeOpen(intent)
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
     * waiting for it. An engine that's already showing the app, as when a car kept it
     * while the phone's screen was closed, is left as it is: restoring into it would
     * rebuild its pages.
     */
    override fun shouldRestoreAndSaveState(): Boolean =
        !(creating && alreadyRestored) && super.shouldRestoreAndSaveState()

    override fun onDestroy() {
        super.onDestroy()
        // After the activity has let go of the engine, which this may end.
        AppEngine.detach(this)
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        AppEngine.navigation?.onRequestPermissionsResult(requestCode, grantResults)
    }
}
