package com.cardinalcarto.cardinal

import androidx.car.app.CarContext
import androidx.car.app.Screen
import androidx.car.app.constraints.ConstraintManager
import androidx.car.app.model.Action
import androidx.car.app.model.Header
import androidx.car.app.model.ItemList
import androidx.car.app.model.ListTemplate
import androidx.car.app.model.Row
import androidx.car.app.model.Template
import androidx.car.app.navigation.model.MapWithContentTemplate
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner

/**
 * The saved places the phone offers to get directions to ([CarBridge.places]), opened
 * from the Destinations panel ([CarTripScreen]), in a list on the left over the car's
 * map: the top of Saved, or one of its lists ([listId], as the phone sent it), as Saved
 * has them (`car_destinations.dart`). At the top the pinned places come first; then the
 * lists, each opening a screen of its own; then the places, each with its name and the
 * line under it. As many show
 * as the car allows, which is fewer while driving. Only on cars of API 7 and later, as
 * Destinations is.
 *
 * Choosing a place asks the phone for directions there ([CarBridge.go]); the list shows
 * the car's own loading indicator until the trip starts, or the phone says why it
 * couldn't, and [CarTripScreen] comes back to show either. The list follows what the
 * phone sends, and closes if it's emptied or gone.
 */
class CarPlacesScreen(carContext: CarContext, private val listId: String? = null) :
    Screen(carContext) {
    /** The ID of the place chosen, while the phone finds directions to it. */
    private var chosen: String? = null

    private val changed: () -> Unit = {
        val places = pinned() + places()
        if (places.isEmpty() && lists().isEmpty()) {
            screenManager.remove(this)
        } else {
            if (places.none { it["id"] == chosen }) chosen = null
            invalidate()
        }
    }

    init {
        CarBridge.onPlaces.add(changed)
        lifecycle.addObserver(
            object : DefaultLifecycleObserver {
                override fun onDestroy(owner: LifecycleOwner) {
                    CarBridge.onPlaces.remove(changed)
                }
            },
        )
    }

    /** The saved places at the top, or the list shown. */
    private fun section(): Map<*, *>? {
        val saved = CarBridge.places?.get("saved") as? Map<*, *> ?: return null
        return if (listId == null) saved else find(saved, listId)
    }

    private fun find(list: Map<*, *>, id: String): Map<*, *>? {
        for (child in children(list)) {
            if (child["id"] == id) return child
            find(child, id)?.let { return it }
        }
        return null
    }

    private fun children(list: Map<*, *>?): List<Map<*, *>> =
        (list?.get("lists") as? List<*>).orEmpty().mapNotNull { it as? Map<*, *> }

    private fun lists(): List<Map<*, *>> = children(section())

    private fun places(): List<Map<*, *>> = rows("places")

    /** The pinned places, which the top of Saved has before its lists. */
    private fun pinned(): List<Map<*, *>> = if (listId == null) rows("pinned") else emptyList()

    private fun rows(key: String): List<Map<*, *>> =
        (section()?.get(key) as? List<*>).orEmpty().mapNotNull { it as? Map<*, *> }

    override fun onGetTemplate(): Template {
        val section = section()
        val title = (section?.get(if (listId == null) "title" else "name") as? String).orEmpty()
        val list = if (chosen == null) itemList() else null
        val content = ListTemplate.Builder()
            .setHeader(Header.Builder().setTitle(title).setStartHeaderAction(Action.BACK).build())
        if (list == null) content.setLoading(true) else content.setSingleList(list)
        return MapWithContentTemplate.Builder().setContentTemplate(content.build()).build()
    }

    private fun itemList(): ItemList {
        var room = carListLimit(carContext)
        val list = ItemList.Builder()
        fun addPlaces(places: List<Map<*, *>>) {
            for (place in places) {
                if (room <= 0) return
                val id = place["id"] as? String ?: continue
                val name = (place["name"] as? String)?.takeIf { it.isNotEmpty() } ?: continue
                val row = Row.Builder().setTitle(name).setOnClickListener {
                    chosen = id
                    invalidate()
                    CarBridge.go(id)
                }
                (place["detail"] as? String)?.takeIf { it.isNotEmpty() }?.let(row::addText)
                list.addItem(row.build())
                room--
            }
        }
        addPlaces(pinned())
        val lists = lists().filter { it["id"] is String }.take(room.coerceAtLeast(0))
        room -= lists.size
        for (child in lists) {
            val id = child["id"] as String
            list.addItem(
                Row.Builder().setTitle((child["name"] as? String).orEmpty()).setBrowsable(true)
                    .setOnClickListener {
                        screenManager.push(CarPlacesScreen(carContext, id))
                    }.build(),
            )
        }
        addPlaces(places())
        return list.build()
    }
}

/**
 * How many rows the car shows in a list, as it says ([ConstraintManager]'s list limit;
 * fewer while driving is the car's own doing); places past it are cut off.
 */
fun carListLimit(carContext: CarContext): Int {
    // The library asks the car, and falls back to its own default if it can't.
    val limit = carContext.getCarService(ConstraintManager::class.java)
        .getContentLimit(ConstraintManager.CONTENT_LIMIT_TYPE_LIST)
    if (limit != loggedListLimit) {
        loggedListLimit = limit
        android.util.Log.i("CardinalCar", "The car's list limit: $limit")
    }
    return limit
}

private var loggedListLimit: Int? = null
