package com.cardinalcarto.cardinal

import android.content.Context
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel

/**
 * Carries the trip from the phone's Flutter engine to a car's screen, and the car's
 * buttons back: Android's `CarPlayBridge.swift`.
 *
 * The phone's engine (`car_link.dart`, on `cardinal/car`) sends where the map's tiles
 * come from (`map`), the trip's line (`route`) and where the trip stands (`trip`, null
 * with no trip); with no trip, where free drive puts you (`here`); and what the car
 * offers to get directions to (`places`), with why the last place chosen couldn't be
 * got to (`directions`, null once that's past; see `car_destinations.dart`). The latest
 * of each is kept and passed on to:
 *
 * - [CarTripScreen], which shows the trip in Android Auto's templates ([onTrip]), and
 *   with no trip the Destinations panel ([onPlaces]) and why the last place couldn't
 *   be got to ([onDirections]); and [CarPlacesScreen], the saved places;
 * - the engine that draws the car's map (`car_screen.dart`, on `cardinal/car/screen`,
 *   started by [CarMapSurface]), once it says it's `ready`, since it starts after the
 *   car connects and may start in the middle of a trip. It's sent `here` too. Its
 *   `map` message also says
 *   where to keep the map's files, as it has no plugins to ask, and it's told what of
 *   it the car's templates cover (`covered`).
 *
 * The phone's engine sends only while a car is connected: it's told as one connects
 * and goes (`connected`, `disconnected`), and asks when it starts (`hello`), in case
 * the car was there first. The phone's engine is the app's ([AppEngine]), which a car
 * starts if the phone's screen hasn't.
 *
 * Everything here is on the main thread, as Flutter's channels and the car's calls are.
 */
object CarBridge {
    private var phone: MethodChannel? = null
    private var phoneReady = false
    private var screen: MethodChannel? = null
    private var screenReady = false
    private var connected = false
    private var visible = false
    private var autoDrive = false
    private var pendingNavigation: String? = null
    private var files: Context? = null

    private var map: Map<*, *>? = null
    private var covered: Map<String, Double>? = null
    private var route: Any? = null
    private var here: Any? = null

    /** Where the trip stands, as the phone last said; null with no trip. */
    var trip: Map<*, *>? = null
        private set

    /** Called with [trip] as it changes, while a car is connected. */
    var onTrip: ((Map<*, *>?) -> Unit)? = null

    /** What the car offers to get directions to, as the phone last said. */
    var places: Map<*, *>? = null
        private set

    /** Called as [places] changes; the screens showing them each add one. */
    val onPlaces = LinkedHashSet<() -> Unit>()

    /** Why the last place chosen couldn't be got to (`{status}`); null when it could, or
     * once that's past. */
    var directions: Map<*, *>? = null
        private set

    /** Called with [directions] as it changes. */
    var onDirections: ((Map<*, *>?) -> Unit)? = null

    var onConfirmDirections: ((Map<*, *>, (Boolean) -> Unit) -> Unit)? = null
    var onChooseDestination: ((Map<*, *>, (Int?) -> Unit) -> Unit)? = null
    var onFinding: ((String) -> Unit)? = null

    /** Listens to the phone's engine, from when it's made. */
    fun attachPhone(messenger: BinaryMessenger) {
        val channel = MethodChannel(messenger, "cardinal/car")
        channel.setMethodCallHandler { call, result ->
            when (call.method) {
                "hello" -> {
                    phoneReady = true
                    result.success(if (connected) sessionState() else false)
                }
                "map" -> {
                    map = call.arguments as? Map<*, *>
                    sendMap()
                    result.success(null)
                }
                "route" -> {
                    route = call.arguments
                    if (screenReady) screen?.invokeMethod("route", route)
                    result.success(null)
                }
                "trip" -> {
                    setTrip(call.arguments as? Map<*, *>)
                    result.success(null)
                }
                "here" -> {
                    here = call.arguments
                    if (screenReady) screen?.invokeMethod("here", here)
                    result.success(null)
                }
                "places" -> {
                    places = call.arguments as? Map<*, *>
                    onPlaces.toList().forEach { it() }
                    result.success(null)
                }
                "finding" -> {
                    val message = call.arguments as? String
                    if (connected && message != null) onFinding?.invoke(message)
                    result.success(null)
                }
                "chooseDestination" -> {
                    val choose = onChooseDestination
                    val choices = call.arguments as? Map<*, *>
                    if (connected && choose != null && choices != null) {
                        choose(choices) { result.success(it) }
                    } else {
                        result.success(null)
                    }
                }
                "confirmDirections" -> {
                    val confirm = onConfirmDirections
                    val words = call.arguments as? Map<*, *>
                    if (connected && confirm != null && words != null) {
                        confirm(words) { result.success(it) }
                    } else {
                        result.success(false)
                    }
                }
                "directions" -> {
                    setDirections(call.arguments as? Map<*, *>)
                    result.success(null)
                }
                else -> result.notImplemented()
            }
        }
        phone = channel
    }

    /**
     * The phone's engine is gone, and its trip with it. The car's map stays where it
     * is: where its tiles come from hasn't changed.
     */
    fun detachPhone() {
        phone?.setMethodCallHandler(null)
        phone = null
        phoneReady = false
        route = null
        here = null
        if (screenReady) screen?.invokeMethod("here", null)
        if (trip != null) setTrip(null)
        places = null
        onPlaces.toList().forEach { it() }
        if (directions != null) setDirections(null)
    }

    // The session can start and stop showing its map before Dart has
    // installed a channel handler. Send the current state at hello.
    private fun sessionState() = mapOf(
        "visible" to visible,
        "autoDrive" to autoDrive,
        "navigate" to pendingNavigation,
    ).also { pendingNavigation = null }

    fun navigate(uri: String) {
        if (!connected) return
        if (phoneReady) phone?.invokeMethod("navigate", uri) else pendingNavigation = uri
    }

    /** Android Auto's review mode applies only to drives begun in this session. */
    fun enableAutoDrive() {
        // The library can replay AUTO_DRIVE as the screen registers its
        // callback, even before setConnected(true).
        if (autoDrive) return
        autoDrive = true
        if (connected && phoneReady) phone?.invokeMethod("autoDrive", null)
    }

    fun setVisible(shown: Boolean) {
        visible = shown
        if (connected && phoneReady) phone?.invokeMethod("visible", shown)
    }

    /** A car connected or went: the phone's engine starts or stops sending. */
    fun setConnected(connected: Boolean) {
        this.connected = connected
        if (!connected) {
            visible = false
            autoDrive = false
            pendingNavigation = null
            // What's kept is of a trip the car no longer shows; a car that connects
            // again is sent it all anew.
            map = null
            route = null
            trip = null
            here = null
            places = null
            directions = null
        }
        if (!phoneReady) return
        if (connected) phone?.invokeMethod("connected", sessionState())
        else phone?.invokeMethod("disconnected", null)
    }

    /**
     * Listens to the engine that draws the car's map, and sends it what's kept once
     * it's ready. The map's files go in [context]'s folders.
     */
    fun attachScreen(context: Context, messenger: BinaryMessenger) {
        files = context.applicationContext
        val channel = MethodChannel(messenger, "cardinal/car/screen")
        channel.setMethodCallHandler { call, result ->
            if (call.method == "tilesPruned") {
                val tiles = call.argument<Number>("tiles")
                val bytes = call.argument<Number>("bytes")
                if (tiles != null && bytes != null) {
                    NavLog.i("sparkle", "memory pressure map=car pruned_tiles=$tiles estimated_bytes=$bytes")
                }
                result.success(null)
                return@setMethodCallHandler
            }
            if (call.method != "ready") {
                result.notImplemented()
                return@setMethodCallHandler
            }
            result.success(null)
            screenReady = true
            covered?.let { channel.invokeMethod("covered", it) }
            sendMap()
            route?.let { channel.invokeMethod("route", it) }
            channel.invokeMethod("trip", trip)
            channel.invokeMethod("here", here)
        }
        screen = channel
    }

    /** The car's map is gone, with its engine. */
    fun detachScreen() {
        screen?.setMethodCallHandler(null)
        screen = null
        screenReady = false
        covered = null
    }

    /**
     * Tells the car's map how much of each of its edges the car's templates cover, in
     * the map's pixels, so it keeps the trip clear of them.
     */
    fun setCovered(left: Double, top: Double, right: Double, bottom: Double) {
        val covered = mapOf("left" to left, "top" to top, "right" to right, "bottom" to bottom)
        if (covered == this.covered) return
        this.covered = covered
        if (screenReady) screen?.invokeMethod("covered", covered)
    }

    /** Tells the car's map to show the rest of the trip, or to follow it again. */
    fun setOverview(overview: Boolean) {
        if (screenReady) screen?.invokeMethod("camera", if (overview) "overview" else "follow")
    }

    /** The car's End button. */
    fun endTrip() {
        NavLog.i("CardinalCar", "Ending the trip for the car (app engine there: ${phone != null})")
        phone?.invokeMethod("end", null)
    }

    /** The place sent under [id] in [places] was chosen: the phone gets directions to it. */
    fun go(id: String) {
        phone?.invokeMethod("go", id)
    }

    /** The car's mute button. */
    fun setMuted(muted: Boolean) {
        phone?.invokeMethod("setMuted", muted)
    }

    private fun setTrip(trip: Map<*, *>?) {
        this.trip = trip
        if (screenReady) screen?.invokeMethod("trip", trip)
        onTrip?.invoke(trip)
    }

    private fun setDirections(directions: Map<*, *>?) {
        this.directions = directions
        onDirections?.invoke(directions)
    }

    private fun sendMap() {
        val map = map ?: return
        val files = files ?: return
        if (!screenReady) return
        // Where path_provider puts the phone's: the car's map keeps its files beside them.
        val config = HashMap<Any?, Any?>(map)
        config["support"] = files.filesDir.path
        config["cache"] = files.cacheDir.path
        screen?.invokeMethod("map", config)
    }
}
