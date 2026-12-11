package com.cardinalcarto.cardinal

import android.app.Presentation
import android.graphics.Rect
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.text.format.DateFormat
import androidx.car.app.AppManager
import androidx.car.app.CarContext
import androidx.car.app.SurfaceCallback
import androidx.car.app.SurfaceContainer
import io.flutter.FlutterInjector
import io.flutter.embedding.android.FlutterView
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.embedding.engine.dart.DartExecutor
import io.flutter.embedding.engine.systemchannels.SettingsChannel

/**
 * The app's map on a car's screen, under Android Auto's templates.
 *
 * Android Auto gives a navigation app a surface to draw its map on. The map is
 * Flutter's, drawn by an engine of its own (`car_screen.dart`, started at `carMain`):
 * the app's engine ([AppEngine]) has the phone's screen.
 *
 * The engine draws as it does on the phone, into a [FlutterView], which is shown on the
 * car's surface by way of a virtual display: the surface is the display's, and the view
 * is in a [Presentation] on it. Flutter can be pointed straight at a surface, without a
 * view, but on the car's that crashed in its GL setup (tried 2026-11-28, Flutter
 * 3.47.9, a Moto G Play), and a surface the app has connected to itself stays taken
 * if the app dies, where the system lets go of a virtual display's.
 *
 * What the templates cover (the surface's visible area) is sent to the map, which keeps
 * the trip clear of it, and so is the car's light or dark theme, which the view's own
 * context doesn't reliably have.
 *
 * The engine gets no plugins, as on CarPlay: several of the app's keep one channel for
 * the whole app, which a second registration would take from the phone's engine.
 */
class CarMapSurface(private val carContext: CarContext) : SurfaceCallback {
    private var engine: FlutterEngine? = null
    private var display: VirtualDisplay? = null
    private var presentation: Presentation? = null
    private var view: FlutterView? = null
    private var width = 0
    private var height = 0
    private var dpi = 0
    private var visible: Rect? = null

    /** Starts the map's engine, and asks the car for a surface to draw on. */
    fun start() {
        val context = carContext.applicationContext
        val engine = FlutterEngine(context, null, false)
        this.engine = engine
        CarBridge.attachScreen(context, engine.dartExecutor.binaryMessenger)
        sendSettings()
        engine.dartExecutor.executeDartEntrypoint(
            DartExecutor.DartEntrypoint(
                FlutterInjector.instance().flutterLoader().findAppBundlePath(),
                "carMain",
            ),
        )
        try {
            carContext.getCarService(AppManager::class.java).setSurfaceCallback(this)
        } catch (e: RuntimeException) {
            // The trip still shows in the templates, over no map.
            NavLog.w(TAG, "The car gave no surface for the map", e)
        }
    }

    /** Whether the car shows the app: Flutter draws frames only while it does. */
    fun setShown(shown: Boolean) {
        val lifecycle = engine?.lifecycleChannel ?: return
        if (shown) lifecycle.appIsResumed() else lifecycle.appIsPaused()
    }

    /** Tells the map what a view would of the car's settings: its theme, above all. */
    fun sendSettings() {
        val engine = engine ?: return
        engine.settingsChannel.startMessage()
            .setTextScaleFactor(1f)
            .setNativeSpellCheckServiceDefined(false)
            .setBrieflyShowPassword(false)
            .setUse24HourFormat(DateFormat.is24HourFormat(carContext))
            .setPlatformBrightness(
                if (carContext.isDarkMode) {
                    SettingsChannel.PlatformBrightness.dark
                } else {
                    SettingsChannel.PlatformBrightness.light
                },
            )
            .send()
    }

    /** The car is gone: the map's engine goes with it. */
    fun destroy() {
        val engine = engine ?: return
        this.engine = null
        CarBridge.detachScreen()
        hide()
        engine.destroy()
    }

    override fun onSurfaceAvailable(surfaceContainer: SurfaceContainer) {
        val engine = engine ?: return
        val surface = surfaceContainer.surface ?: return
        // The car may give a new surface without taking the old one away.
        hide()
        width = surfaceContainer.width
        height = surfaceContainer.height
        dpi = surfaceContainer.dpi
        NavLog.i(TAG, "The car's surface: $width x $height at $dpi dpi")
        try {
            val display = carContext.getSystemService(DisplayManager::class.java)
                .createVirtualDisplay(
                    "CardinalCarMap",
                    width,
                    height,
                    dpi,
                    surface,
                    DisplayManager.VIRTUAL_DISPLAY_FLAG_OWN_CONTENT_ONLY,
                )
            this.display = display
            val presentation = Presentation(carContext, display.display)
            val view = FlutterView(presentation.context)
            presentation.setContentView(view)
            view.attachToFlutterEngine(engine)
            presentation.show()
            this.presentation = presentation
            this.view = view
        } catch (e: RuntimeException) {
            // The trip still shows in the templates, over no map.
            NavLog.w(TAG, "Couldn't show the map on the car's surface", e)
            hide()
            return
        }
        // After the view has sent what its own context says of them.
        sendSettings()
        sendArea()
    }

    override fun onVisibleAreaChanged(visibleArea: Rect) {
        NavLog.i(TAG, "The car's visible area: $visibleArea")
        visible = Rect(visibleArea)
        sendArea()
    }

    override fun onSurfaceDestroyed(surfaceContainer: SurfaceContainer) {
        NavLog.i(TAG, "The car's surface is gone")
        hide()
    }

    /** Takes the map off the surface, and lets go of the surface. */
    private fun hide() {
        try {
            view?.detachFromFlutterEngine()
            presentation?.dismiss()
        } catch (e: RuntimeException) {
            NavLog.w(TAG, "Couldn't take the map off the car's surface", e)
        }
        display?.release()
        view = null
        presentation = null
        display = null
    }

    /**
     * Tells the map how much of each edge the templates cover, in the map's own
     * (density-independent) pixels.
     */
    private fun sendArea() {
        if (width <= 0 || height <= 0 || dpi <= 0) return
        // An area that's empty or off the surface says nothing of what's covered.
        val area = visible?.takeIf { !it.isEmpty && it.intersects(0, 0, width, height) }
            ?: Rect(0, 0, width, height)
        val scale = dpi / 160.0
        CarBridge.setCovered(
            left = area.left.coerceIn(0, width) / scale,
            top = area.top.coerceIn(0, height) / scale,
            right = (width - area.right).coerceIn(0, width) / scale,
            bottom = (height - area.bottom).coerceIn(0, height) / scale,
        )
    }

    private companion object {
        const val TAG = "CardinalCar"
    }
}
