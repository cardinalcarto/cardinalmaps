package com.cardinalcarto.cardinal

import android.graphics.Color
import androidx.car.app.CarContext
import androidx.car.app.CarToast
import androidx.car.app.Screen
import androidx.car.app.model.Action
import androidx.car.app.model.ActionStrip
import androidx.car.app.model.CarColor
import androidx.car.app.model.CarIcon
import androidx.car.app.model.DateTimeWithZone
import androidx.car.app.model.Distance
import androidx.car.app.model.Header
import androidx.car.app.model.ItemList
import androidx.car.app.model.ListTemplate
import androidx.car.app.model.MessageTemplate
import androidx.car.app.model.Row
import androidx.car.app.model.Template
import androidx.car.app.navigation.NavigationManager
import androidx.car.app.navigation.NavigationManagerCallback
import androidx.car.app.navigation.model.Destination
import androidx.car.app.navigation.model.Maneuver
import androidx.car.app.navigation.model.MapWithContentTemplate
import androidx.car.app.navigation.model.MessageInfo
import androidx.car.app.navigation.model.NavigationTemplate
import androidx.car.app.navigation.model.RoutingInfo
import androidx.car.app.navigation.model.Step
import androidx.car.app.navigation.model.TravelEstimate
import androidx.car.app.navigation.model.Trip
import androidx.core.graphics.drawable.IconCompat
import java.util.TimeZone

/**
 * A car's one screen: the trip the phone is navigating, in Android Auto's navigation
 * template, over the app's own map ([CarMapSurface]).
 *
 * It's filled from what the phone's engine says of the trip (`car_trip.dart`, through
 * [CarBridge]), as CarPlay's is (`CarPlaySceneDelegate.swift`):
 *
 * - on the route, the next maneuver, with its icon from the app's icon font and the
 *   distance to it, and the trip's distance, time left and arrival time;
 * - otherwise what the phone's status card says, in the maneuver's place: waiting for
 *   GPS, off the route, finding a new route, arrived;
 * - End, and map buttons to mute and to show the rest of the trip or follow again.
 *
 * The trip is also given to the car as navigation under way ([NavigationManager]),
 * which is what feeds instrument clusters and head-up displays, and what has another
 * app's navigation stop when this one starts. When the car says to stop, because
 * another app's started, the trip ends as from End.
 *
 * With no trip, the map shows where you are (free drive, drawn by the car's map), beside
 * the Destinations panel on the left: the places to get directions to that the phone
 * sends (`car_destinations.dart`). A place chosen there, or in the saved places it
 * opens ([CarPlacesScreen]), becomes a trip, and this screen comes back to show it; if
 * it couldn't, the car's brief message (a toast) says why, in the words the trip's
 * status uses.
 */
class CarTripScreen(carContext: CarContext) : Screen(carContext) {
    private val navigation = carContext.getCarService(NavigationManager::class.java)
    private var trip: Map<*, *>? = CarBridge.trip
    private var navigating = false

    /**
     * Whether the car has said to stop, and the trip hasn't ended yet. The phone still
     * says where the trip stands until it has, and that mustn't start navigation with
     * the car again.
     */
    private var stopping = false

    /** Whether the map shows the rest of the trip rather than following. */
    private var overview = false

    /** What the template and the car's trip were last made from, so each is made again
     * only when what it shows changes: the trip's message changes at every fix. */
    private var shownKey: String? = null
    private var tripKey: String? = null

    private val glyphs = HashMap<Int, CarIcon?>()

    /** What the template shows with no trip: which lists of places it has buttons for. */
    private var shownPlaces: String? = null
    private val placesChanged = {
        val key = placesKey()
        if (key != shownPlaces) {
            shownPlaces = key
            if (recents().none { it["id"] == chosen }) chosen = null
            if (trip == null) invalidate()
        }
    }

    /** The ID of the recent search chosen in Destinations, while the phone finds
     * directions to it: Destinations shows the car's loading indicator meanwhile. */
    private var chosen: String? = null

    init {
        navigation.setNavigationManagerCallback(
            object : NavigationManagerCallback {
                override fun onAutoDriveEnabled() {
                    CarBridge.enableAutoDrive()
                }

                override fun onStopNavigation() {
                    // The car has already taken navigation away: there's nothing to end
                    // with it, only the trip.
                    NavLog.i(TAG, "The car said to stop navigating")
                    navigating = false
                    stopping = true
                    screenManager.popToRoot()
                    CarBridge.endTrip()
                }
            },
        )
        CarBridge.onTrip = { trip ->
            if (trip != null) chosen = null
            // A trip started from a list of places, or on the phone while one was open:
            // back here to show it. (Nothing to pop at the root.)
            // Keep choices open over continuing guidance. The old trip
            // ends before the replacement starts.
            if (trip != null && this.trip == null) screenManager.popToRoot()
            show(trip)
        }
        CarBridge.onPlaces.add(placesChanged)
        CarBridge.onFinding = { message ->
            screenManager.popToRoot()
            chosen = null
            invalidate()
            CarToast.makeText(carContext, message, CarToast.LENGTH_SHORT).show()
        }
        CarBridge.onChooseDestination = { choices, answer ->
            screenManager.popToRoot()
            screenManager.pushForResult(DestinationChoiceScreen(carContext, choices)) { result ->
                answer(result as? Int)
            }
        }
        CarBridge.onConfirmDirections = { words, answer ->
            // Saved lists can already be at the screen limit.
            screenManager.popToRoot()
            screenManager.pushForResult(ConfirmDirectionsScreen(carContext, words)) { result ->
                if (result != true) {
                    chosen = null
                    invalidate()
                }
                answer(result == true)
            }
        }
        CarBridge.onDirections = { directions ->
            val status = directions?.get("status") as? String
            if (!status.isNullOrEmpty()) {
                // Back from the list the place was chosen in, if it was, to Destinations,
                // and the car's own brief message says why it couldn't be got to.
                screenManager.popToRoot()
                chosen = null
                invalidate()
                CarToast.makeText(carContext, status, CarToast.LENGTH_LONG).show()
            }
        }
        show(trip)
    }

    /** The car is gone. */
    fun close() {
        CarBridge.onTrip = null
        CarBridge.onPlaces.remove(placesChanged)
        CarBridge.onDirections = null
        CarBridge.onFinding = null
        CarBridge.onChooseDestination = null
        CarBridge.onConfirmDirections = null
        end()
        try {
            navigation.clearNavigationManagerCallback()
        } catch (e: RuntimeException) {
            NavLog.w(TAG, "Couldn't let go of the car's navigation", e)
        }
    }

    private fun show(trip: Map<*, *>?) {
        this.trip = trip
        if (trip == null || trip["state"] == "arrived") {
            overview = false
            stopping = false
            end()
        } else {
            if (!stopping) begin()
            tellCar(trip)
        }
        val key = templateKey(trip)
        if (key != shownKey) {
            shownKey = key
            invalidate()
        }
    }

    // MARK: Navigation, as the car knows it

    private fun begin() {
        if (navigating) return
        try {
            navigation.navigationStarted()
            navigating = true
            // Asked, not told: the car's library drops the call without a word if the
            // car refuses it, as a real head unit does for an app that isn't from Play.
            NavLog.i(TAG, "Asked the car to start navigation")
        } catch (e: RuntimeException) {
            NavLog.w(TAG, "Couldn't start navigation with the car", e)
        }
    }

    private fun end() {
        tripKey = null
        if (!navigating) return
        navigating = false
        try {
            navigation.navigationEnded()
            NavLog.i(TAG, "Asked the car to end navigation")
        } catch (e: RuntimeException) {
            NavLog.w(TAG, "Couldn't end navigation with the car", e)
        }
    }

    /** Gives the car the trip, for what shows it outside the app's own screen. */
    private fun tellCar(trip: Map<*, *>) {
        if (!navigating) return
        val key = guidanceKey(trip)
        if (key == tripKey) return
        tripKey = key
        try {
            val builder = Trip.Builder()
            val step = step(trip)
            val toManeuver = estimate(trip["toManeuver"], trip["toManeuverSeconds"])
            if (step != null && toManeuver != null) {
                builder.addStep(step, toManeuver)
            } else if (trip["state"] != "arrived") {
                // Nothing to show of the way yet, or for now.
                builder.setLoading(true)
            }
            val name = trip["destination"] as? String
            val remaining = estimate(trip["remaining"], trip["remainingSeconds"])
            if (!name.isNullOrEmpty() && remaining != null && step != null && toManeuver != null) {
                builder.addDestination(Destination.Builder().setName(name).build(), remaining)
            }
            navigation.updateTrip(builder.build())
        } catch (e: RuntimeException) {
            NavLog.w(TAG, "Couldn't give the car the trip", e)
        }
    }

    // MARK: The template

    override fun onGetTemplate(): Template {
        val builder = NavigationTemplate.Builder()
        val trip = trip
        if (trip == null) return idleTemplate(builder)
        val step = step(trip)
        val toManeuver = distance(trip["toManeuver"])
        if (step != null && toManeuver != null) {
            builder.setNavigationInfo(RoutingInfo.Builder().setCurrentStep(step, toManeuver).build())
        } else {
            val words = trip["status"] as? String ?: trip["instruction"] as? String
            if (!words.isNullOrEmpty()) {
                val message = MessageInfo.Builder(words)
                glyph(trip["glyph"])?.let(message::setImage)
                builder.setNavigationInfo(message.build())
            }
        }
        estimate(trip["remaining"], trip["remainingSeconds"])
            ?.let(builder::setDestinationTravelEstimate)

        val end = (trip["end"] as? String)?.takeIf { it.isNotEmpty() } ?: "End"
        builder.setActionStrip(
            ActionStrip.Builder()
                .addAction(
                    Action.Builder().setTitle(end).setOnClickListener { CarBridge.endTrip() }.build(),
                )
                .build(),
        )

        val muted = trip["muted"] == true
        val buttons = ActionStrip.Builder().addAction(
            button(if (muted) R.drawable.ic_car_volume_off else R.drawable.ic_car_volume_up) {
                CarBridge.setMuted(!muted)
            },
        )
        // Once arrived the map shows the destination, and there's nothing to follow.
        if (trip["state"] != "arrived") {
            buttons.addAction(
                button(if (overview) R.drawable.ic_car_recenter else R.drawable.ic_car_overview) {
                    overview = !overview
                    CarBridge.setOverview(overview)
                    shownKey = templateKey(this.trip)
                    invalidate()
                },
            )
        }
        return builder.setMapActionStrip(buttons.build()).build()
    }

    /**
     * The template with no trip: the Destinations panel on the left, over the map, when
     * there's anything in it (`car_destinations.dart`): a row that opens the saved places
     * ([CarPlacesScreen]), then the recent searches, newest first, each started from as
     * it's chosen. With nothing to offer, or on a car older than API 7, which has
     * no map-with-list template that isn't deprecated, just the map.
     */
    private fun idleTemplate(builder: NavigationTemplate.Builder): Template {
        val places = CarBridge.places
        val recents = recents()
        val saved = savedTitle()
        if (carContext.carAppApiLevel < 7 || places == null || (recents.isEmpty() && saved == null)) {
            // The template must have an action: the app's icon, with nothing to offer.
            return builder.setActionStrip(ActionStrip.Builder().addAction(Action.APP_ICON).build())
                .build()
        }
        val title = (places["title"] as? String).orEmpty()
        val content = ListTemplate.Builder().setHeader(Header.Builder().setTitle(title).build())
        if (chosen != null) {
            content.setLoading(true)
        } else {
            val list = ItemList.Builder()
            if (saved != null) {
                list.addItem(
                    Row.Builder().setTitle(saved).setBrowsable(true).setOnClickListener {
                        screenManager.push(CarPlacesScreen(carContext))
                    }.build(),
                )
            }
            // As many as the car's list holds, the saved places' row counted: the rest
            // are cut off. The row scrolls away with them; a list has no fixed rows.
            val room = carListLimit(carContext) - (if (saved != null) 1 else 0)
            for (place in recents.take(room.coerceAtLeast(0))) {
                val id = place["id"] as? String ?: continue
                val row = Row.Builder().setTitle(place["name"] as String).setOnClickListener {
                    chosen = id
                    invalidate()
                    CarBridge.go(id)
                }
                (place["detail"] as? String)?.takeIf { it.isNotEmpty() }?.let(row::addText)
                list.addItem(row.build())
            }
            content.setSingleList(list.build())
        }
        return MapWithContentTemplate.Builder().setContentTemplate(content.build()).build()
    }

    /** The recent searches Destinations offers, with a name each. */
    private fun recents(): List<Map<*, *>> =
        (CarBridge.places?.get("recent") as? List<*>).orEmpty().mapNotNull { place ->
            (place as? Map<*, *>)?.takeIf { !(it["name"] as? String).isNullOrEmpty() }
        }

    /** The title of the row that opens the saved places, if there are any. */
    private fun savedTitle(): String? {
        val section = CarBridge.places?.get("saved") as? Map<*, *> ?: return null
        if ((section["places"] as? List<*>).isNullOrEmpty() &&
            (section["pinned"] as? List<*>).isNullOrEmpty() &&
            (section["lists"] as? List<*>).isNullOrEmpty()
        ) {
            return null
        }
        return (section["title"] as? String)?.takeIf { it.isNotEmpty() }
    }

    /** What Destinations shows: it's made again when this changes. */
    private fun placesKey(): String =
        listOf(
            CarBridge.places?.get("title"),
            recents().map { listOf(it["id"], it["name"], it["detail"]) },
            savedTitle(),
        ).toString()

    private fun button(icon: Int, onClick: () -> Unit): Action =
        Action.Builder()
            .setIcon(
                CarIcon.Builder(IconCompat.createWithResource(carContext, icon))
                    .setTint(CarColor.DEFAULT)
                    .build(),
            )
            .setOnClickListener(onClick)
            .build()

    /** What the template shows of [trip]: it's made again when this changes. */
    private fun templateKey(trip: Map<*, *>?): String? {
        if (trip == null) return null
        val minutes = (number(trip["remainingSeconds"]) ?: 0.0).toLong() / 60
        return listOf(
            guidanceKey(trip),
            trip["remaining"],
            minutes,
            trip["muted"],
            trip["end"],
            overview,
        ).joinToString("|")
    }

    /** The maneuver or status [trip] has, and how far off the maneuver is. */
    private fun guidanceKey(trip: Map<*, *>): String =
        listOf(
            trip["state"],
            trip["route"],
            trip["step"],
            trip["instruction"],
            trip["status"],
            trip["glyph"],
            trip["toManeuver"],
            trip["destination"],
        ).joinToString("|")

    // MARK: Reading the trip

    /** The next maneuver; null when the phone shows a status in its place. */
    private fun step(trip: Map<*, *>): Step? {
        val instruction = trip["instruction"] as? String ?: return null
        val maneuver = Maneuver.Builder(
            carManeuverType(
                trip["maneuver"] as? String,
                trip["modifier"] as? String,
                leftHandTraffic = trip["drivingSide"] == "left",
            ),
        )
        glyph(trip["glyph"])?.let(maneuver::setIcon)
        return Step.Builder(instruction).setManeuver(maneuver.build()).build()
    }

    /** The app's icon at [codePoint] of its icon font, for the car to tint. */
    private fun glyph(codePoint: Any?): CarIcon? {
        val code = (codePoint as? Number)?.toInt() ?: return null
        return glyphs.getOrPut(code) {
            IconFont.draw(carContext, code, GLYPH_SIZE, Color.WHITE)?.let {
                CarIcon.Builder(IconCompat.createWithBitmap(it)).setTint(CarColor.DEFAULT).build()
            }
        }
    }

    private fun number(value: Any?): Double? = (value as? Number)?.toDouble()

    /**
     * A distance as the phone rounded it (`value` of `unit`), which the car shows as
     * given: to a tenth where the phone's has one.
     */
    private fun distance(distance: Any?): Distance? {
        val map = distance as? Map<*, *> ?: return null
        val value = number(map["value"])?.takeIf { it >= 0 } ?: return null
        val tenths = value != Math.rint(value)
        val unit = when (map["unit"]) {
            "feet" -> Distance.UNIT_FEET
            "miles" -> if (tenths) Distance.UNIT_MILES_P1 else Distance.UNIT_MILES
            "kilometers" -> if (tenths) Distance.UNIT_KILOMETERS_P1 else Distance.UNIT_KILOMETERS
            else -> Distance.UNIT_METERS
        }
        return Distance.create(value, unit)
    }

    /** [distance] with how long it takes: [seconds] from now. */
    private fun estimate(distance: Any?, seconds: Any?): TravelEstimate? {
        val left = this.distance(distance) ?: return null
        val time = (number(seconds) ?: 0.0).toLong().coerceAtLeast(0)
        val arrival = DateTimeWithZone.create(
            System.currentTimeMillis() + time * 1000,
            TimeZone.getDefault(),
        )
        return TravelEstimate.Builder(left, arrival).setRemainingTimeSeconds(time).build()
    }

    private companion object {
        const val TAG = "CardinalCar"

        /** The side of the square maneuver icons are drawn in, in pixels: the car
         * scales them to what each screen shows. */
        const val GLYPH_SIZE = 128
    }
}

/** Select one of the requested destinations. Back keeps the current trip. */
private class DestinationChoiceScreen(carContext: CarContext, private val choices: Map<*, *>) :
    Screen(carContext) {
    @Suppress("DEPRECATION") // API 2 hosts predate Header.
    override fun onGetTemplate(): Template {
        val list = ItemList.Builder()
        val places = choices["places"] as List<*>
        places.take(carListLimit(carContext)).forEachIndexed { index, place ->
            val entry = place as Map<*, *>
            val row = Row.Builder().setTitle(entry["name"] as String)
                .setOnClickListener {
                    setResult(index)
                    finish()
                }
            (entry["detail"] as? String)?.takeIf { it.isNotBlank() }?.let(row::addText)
            list.addItem(row.build())
        }
        return ListTemplate.Builder()
            .setTitle(choices["title"] as String)
            .setHeaderAction(Action.BACK)
            .setSingleList(list.build())
            .build()
    }
}

/** Back dismisses the screen without approving the request. */
private class ConfirmDirectionsScreen(carContext: CarContext, private val words: Map<*, *>) :
    Screen(carContext) {
    @Suppress("DEPRECATION") // A navigation intent can arrive on an API 2 host.
    override fun onGetTemplate(): Template =
        MessageTemplate.Builder(words["status"] as String)
            .setHeaderAction(Action.BACK)
            .addAction(action("cancel", false))
            .addAction(action("proceed", true))
            .build()

    private fun action(key: String, proceed: Boolean): Action =
        Action.Builder().setTitle(words[key] as String).setOnClickListener {
            setResult(proceed)
            finish()
        }.build()
}
