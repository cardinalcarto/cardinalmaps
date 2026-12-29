package com.cardinalcarto.cardinal

import android.content.Intent
import android.content.pm.ApplicationInfo
import android.content.res.Configuration
import androidx.car.app.CarAppService
import androidx.car.app.Screen
import androidx.car.app.Session
import androidx.car.app.SessionInfo
import androidx.car.app.validation.HostValidator
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner

/**
 * The app on Android Auto: the trip the phone is navigating, on a car's screen.
 *
 * Android Auto binds to this when the app is opened in the car, and each connection
 * gets a [CarSession]. See `docs/android-auto.md` for how the pieces fit.
 */
class CardinalCarAppService : CarAppService() {
    /**
     * Who may show the app: Android Auto and the other hosts Google lists with the
     * library; anything, in a debuggable build, for development hosts.
     */
    override fun createHostValidator(): HostValidator =
        if (applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE != 0) {
            HostValidator.ALLOW_ALL_HOSTS_VALIDATOR
        } else {
            HostValidator.Builder(applicationContext)
                .addAllowedHosts(androidx.car.app.R.array.hosts_allowlist_sample)
                .build()
        }

    override fun onCreateSession(sessionInfo: SessionInfo): Session = CarSession()
}

private const val TAG = "CardinalCar"

/**
 * One car's connection: its map ([CarMapSurface]) under its one screen
 * ([CarTripScreen]), from when the car opens the app until it lets go of it. While it
 * lasts, the phone's engine is told a car is connected ([CarBridge]).
 */
class CarSession : Session(), DefaultLifecycleObserver {
    private var map: CarMapSurface? = null
    private var screen: CarTripScreen? = null

    init {
        lifecycle.addObserver(this)
    }

    override fun onCreateScreen(intent: Intent): Screen {
        NavLog.i(TAG, "A car opened the app (car API level ${carContext.carAppApiLevel})")
        map = CarMapSurface(carContext).also { it.start() }
        val screen = CarTripScreen(carContext)
        this.screen = screen
        // The app's engine, which has the trip and says where the map's tiles are: started
        // here if the phone's screen hasn't started it.
        AppEngine.carConnected(carContext)
        CarBridge.setConnected(true)
        onNewIntent(intent)
        return screen
    }

    override fun onNewIntent(intent: Intent) {
        intent.navigationUri()?.let(CarBridge::navigate)
    }

    override fun onStart(owner: LifecycleOwner) {
        map?.setShown(true)
        CarBridge.setVisible(true)
    }

    override fun onStop(owner: LifecycleOwner) {
        map?.setShown(false)
        CarBridge.setVisible(false)
    }

    override fun onDestroy(owner: LifecycleOwner) {
        NavLog.i(TAG, "The car let go of the app")
        screen?.close()
        screen = null
        CarBridge.setConnected(false)
        map?.destroy()
        map = null
        AppEngine.carDisconnected()
    }

    /** The car changed its theme, among other things: the map and the icons follow. */
    override fun onCarConfigurationChanged(newConfiguration: Configuration) {
        map?.sendSettings()
        screen?.invalidate()
    }
}
