package com.cardinalcarto.cardinal

import android.app.Activity
import android.content.Context
import android.os.Handler
import android.os.Looper
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.embedding.engine.dart.DartExecutor
import io.flutter.plugin.common.MethodChannel

/**
 * The app's Flutter engine, which runs `main`: the store, the trip and everything the
 * phone's screen shows.
 *
 * It belongs to the app rather than to [MainActivity], because a car's screen needs it
 * too: Android Auto can open the app in the car with the phone's screen never opened,
 * and a trip the car is showing shouldn't end because the app was swiped away on the
 * phone. Whoever needs it first starts it, and it lasts while anyone has a use for it:
 *
 * - the phone's screen, while [MainActivity] exists ([attach], [detach]);
 * - a car, while one is connected ([carConnected], [carDisconnected]);
 * - a trip the car left behind: if the car goes mid-trip with the phone's screen
 *   closed, as when its cable comes loose, the engine stays until the trip ends
 *   ([tripEnded]) or the phone's screen takes it over.
 *
 * With the phone alone, nothing changes: the engine starts with the activity and ends
 * with it, and a trip under way ends with them.
 *
 * Started for a car, the engine has no view. `main` still runs, which is all the car
 * needs; the app's widgets wait, unbuilt, for the state the first activity restores
 * (the engine is made to wait for restoration data, as an activity's own is).
 *
 * Everything here is on the main thread.
 */
object AppEngine {
    private var engine: FlutterEngine? = null
    var navigation: NavigationChannels? = null
        private set
    private val activities = HashSet<Activity>()
    private var car = false

    /** Whether an activity has given the engine its restored state yet. */
    var restored = false
        private set

    /** The engine, started if it isn't running. */
    fun get(context: Context): FlutterEngine {
        engine?.let { return it }
        val app = context.applicationContext
        // With the app's plugins, and waiting for an activity's restoration data.
        val engine = FlutterEngine(app, null, true, true)
        this.engine = engine
        restored = false
        val messenger = engine.dartExecutor.binaryMessenger
        navigation = NavigationChannels(app, messenger)
        // A car's screen is told of the trip from this engine (see `CarBridge`).
        CarBridge.attachPhone(messenger)
        RedemptionLinks.attach(messenger)
        // The app's log lines go to Dart too, for the trip's session log
        // (`native_log.dart`), from whichever thread logs them.
        val log = MethodChannel(messenger, "cardinal/log")
        val main = Handler(Looper.getMainLooper())
        NavLog.sink = { level, message ->
            main.post {
                // Not once the engine they were for is gone.
                if (this.engine === engine) {
                    log.invokeMethod("log", mapOf("level" to level, "message" to message))
                }
            }
        }
        engine.dartExecutor.executeDartEntrypoint(DartExecutor.DartEntrypoint.createDefault())
        return engine
    }

    /** [activity] shows the engine: what asks for permissions asks through it. */
    fun attach(activity: Activity) {
        activities.add(activity)
        navigation?.activity = activity
    }

    /** [activity] has its restored state to give, or has given it. */
    fun markRestored() {
        restored = true
    }

    /** [activity] is gone. Without a car, the engine and its trip go with it. */
    fun detach(activity: Activity) {
        if (!activities.remove(activity)) return
        navigation?.let { if (it.activity === activity) it.activity = activities.firstOrNull() }
        if (activities.isEmpty() && !car) destroy()
    }

    /** A car connected: the engine starts, if the phone's screen hadn't started it. */
    fun carConnected(context: Context) {
        car = true
        get(context)
    }

    /** The car is gone. A trip it was showing goes on, on the phone. */
    fun carDisconnected() {
        car = false
        if (activities.isEmpty() && !NavigationService.showing) destroy()
    }

    /** The trip ended: if it was all the engine was kept for, the engine ends too. */
    fun tripEnded() {
        // Not from inside the engine's own message, which is where this is called.
        Handler(Looper.getMainLooper()).post {
            if (activities.isEmpty() && !car && !NavigationService.showing) destroy()
        }
    }

    private fun destroy() {
        val engine = engine ?: return
        this.engine = null
        // The trip goes with the engine: nothing is left to update the notification,
        // or to end the trip from it.
        navigation?.dispose()
        navigation = null
        CarBridge.detachPhone()
        RedemptionLinks.detach()
        NavLog.sink = null
        engine.destroy()
    }
}
