package com.cardinalcarto.cardinal

import android.app.Activity
import android.content.ComponentCallbacks2
import android.content.Context
import android.content.res.Configuration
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
 * too: Android Auto can open the app in the car with the phone's screen never opened.
 * And a trip under way, turn-by-turn in any mode or go mode, shouldn't end because the
 * phone's screen went: swiped away, backed out of, or destroyed by the system in the
 * background. Whoever needs it first starts it, and it lasts while anyone has a use for
 * it:
 *
 * - the phone's screen, while [MainActivity] exists ([attach], [detach]);
 * - the document picker, while Android has destroyed the screen awaiting its result;
 * - a car, while one is connected ([carConnected], [carDisconnected]);
 * - a trip, while its notification shows ([NavigationService.showing]): if the phone's
 *   screen or the car goes mid-trip, the engine stays until the trip ends
 *   ([tripEnded], as from the notification's End) or the phone's screen takes it over.
 *
 * With none of them, the engine ends.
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

    /** Navigation's voice from on-device synthesis, and recording a voice for it. */
    private var speechPlayer: PcmPlayer? = null
    var voiceRecorder: VoiceRecorder? = null
        private set
    var documentPicker: DocumentPicker? = null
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
        engine.forwardMemoryPressure(app) { activities.isNotEmpty() }
        this.engine = engine
        restored = false
        val messenger = engine.dartExecutor.binaryMessenger
        navigation = NavigationChannels(app, messenger)
        val player = PcmPlayer(messenger)
        speechPlayer = player
        // The microphone is asked for through the activity showing the app, as navigation keeps it.
        voiceRecorder = VoiceRecorder(app, messenger, player) { navigation?.activity }
        documentPicker = DocumentPicker(app, messenger) { navigation?.activity }
        // A car's screen is told of the trip from this engine (see `CarBridge`).
        CarBridge.attachPhone(messenger)
        NavigationIntents.attach(messenger)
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
        voiceRecorder?.activityShown(activity)
    }

    /** [activity] has its restored state to give, or has given it. */
    fun markRestored() {
        restored = true
    }

    /** [activity] is gone. Keep the engine if another client still needs it. */
    fun detach(activity: Activity) {
        if (!activities.remove(activity)) return
        navigation?.let { if (it.activity === activity) it.activity = activities.firstOrNull() }
        // With navigation moved on to another activity, if any: a question asked through
        // this one is answered now.
        voiceRecorder?.activityGone(activity)
        documentPicker?.activityGone(activity)
        destroyIfIdle()
    }

    /** A car connected: the engine starts, if the phone's screen hadn't started it. */
    fun carConnected(context: Context) {
        car = true
        get(context)
    }

    /** The car is gone. A trip it was showing goes on, on the phone. */
    fun carDisconnected() {
        car = false
        destroyIfIdle()
    }

    /** The trip ended: if it was all the engine was kept for, the engine ends too. */
    fun tripEnded() {
        // Not from inside the engine's own message, which is where this is called.
        Handler(Looper.getMainLooper()).post { destroyIfIdle() }
    }

    fun destroyIfIdle() {
        if (activities.isNotEmpty() || car || NavigationService.showing ||
            documentPicker?.awaitingRecreation == true) return
        val engine = engine ?: return
        this.engine = null
        // The next engine is new and waits for an activity's state: one that took this
        // one's as given (`MainActivity.shouldRestoreAndSaveState`) would leave it
        // waiting for ever, the app on its launch screen, as when the system destroys the
        // activity in the background and the process lives on.
        restored = false
        // The trip goes with the engine: nothing is left to update the notification,
        // or to end the trip from it.
        navigation?.dispose()
        navigation = null
        voiceRecorder?.dispose()
        voiceRecorder = null
        documentPicker?.dispose()
        documentPicker = null
        speechPlayer?.dispose()
        speechPlayer = null
        CarBridge.detachPhone()
        NavigationIntents.detach()
        RedemptionLinks.detach()
        NavLog.sink = null
        engine.destroy()
    }
}

/**
 * FlutterActivity forwards trims to its engine. A phone engine kept alive
 * after the activity goes away and the car's engine have no such host.
 * Match FlutterActivity's threshold and avoid a second trim when attached.
 */
@Suppress("DEPRECATION")
internal fun FlutterEngine.forwardMemoryPressure(
    app: Context,
    hasActivity: () -> Boolean = { false },
) {
    val callbacks = object : ComponentCallbacks2, FlutterEngine.EngineLifecycleListener {
        override fun onTrimMemory(level: Int) {
            if (!hasActivity() && level >= ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW) {
                systemChannel.sendMemoryPressureWarning()
            }
        }

        @Deprecated("Only delivered on older Android releases")
        override fun onLowMemory() = systemChannel.sendMemoryPressureWarning()

        override fun onConfigurationChanged(config: Configuration) {}
        override fun onPreEngineRestart() {}
        override fun onEngineWillDestroy() = app.unregisterComponentCallbacks(this)
    }
    app.registerComponentCallbacks(callbacks)
    addEngineLifecycleListener(callbacks)
}
