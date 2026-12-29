package com.cardinalcarto.cardinal

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.graphics.Bitmap
import android.graphics.Color
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import androidx.car.app.notification.CarAppExtender
import androidx.car.app.notification.CarPendingIntent
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.ServiceCompat
import androidx.core.graphics.drawable.IconCompat

private const val NOTIFICATION_ID = 7300
private const val TEST_DRIVE_ID = 7301
private const val ACTION_END = "com.cardinalcarto.cardinal.navigation.END"

/**
 * The foreground service that keeps navigation going with the screen off, and its
 * notification: turn-by-turn's next maneuver, or what the trip's status card says, or
 * go mode's state, with End. One service for whatever is under way: Dart shows it while
 * any of its listeners needs fixes with the screen off (`TripNotification`), so a
 * transfer's turn-by-turn ending inside go mode leaves it running.
 *
 * It's of type location, which makes the app's location access foreground access
 * while it runs, so [NavigationFixes] keeps getting fixes with the screen off; its
 * partial wake lock keeps the CPU up to take them, and Dart to follow the trip with
 * them.
 *
 * Dart shows it from when a trip starts until it ends ([show], [hide]). It's started
 * as an ordinary service and promoted to the foreground as it starts, so that a start
 * the system refuses, such as one without location permission on Android 14 and later,
 * leaves navigation running without it rather than ending the app. Without the
 * notification permission it still runs, and the system lists it in its task manager
 * rather than the notification shade.
 *
 * ## Live Updates
 *
 * A notice with a [Notice.chip] asks to be an Android 16 Live Update: promoted to the top
 * of the shade and the lock screen, with the chip's text and the small icon in the
 * status bar, and with a [Notice.progress] bar of `ProgressStyle`. It asks with
 * `setRequestPromotedOngoing` (the `android.requestPromotedOngoing` extra) and
 * `setShortCriticalText`, on Android 16 (API 36) and later where the rider allows the
 * app's Live Updates (`canPostPromotedNotifications`). Below that, or where they're
 * turned off, it's the ordinary ongoing notification, its [Notice.detail] in the
 * expanded text, without the bar or the chip's icon.
 */
class NavigationService : Service() {
    /** What the notification says, as Dart words it (`NavigationNotice`). */
    data class Notice(
        val title: String,
        val text: String?,
        /** The large icon, a maneuver's, in one of the app's icon fonts. */
        val glyph: Glyph?,
        /** The notification channel's name. */
        val channel: String,
        /** The End action's label. */
        val end: String,
        val turnByTurn: Boolean,
        val testDrive: Boolean,
        /** The header's short line. */
        val subText: String? = null,
        /** A line under [text] when expanded, where it isn't a Live Update. */
        val detail: String? = null,
        /** The status bar chip's text, which asks for a Live Update. */
        val chip: String? = null,
        /** The chip's icon: the small icon, while it's a Live Update. */
        val chipGlyph: Glyph? = null,
        /** A route's badge, as the large icon in [glyph]'s place. */
        val badge: Badge? = null,
        val progress: Progress? = null,
        /** What tapping it opens past the app itself: `go` for go mode's screen. */
        val open: String? = null,
        /**
         * The Directions action's label, while go mode's rider is on a walk or ride on the
         * streets: it opens the app past itself to `directions`, turn-by-turn for that leg.
         */
        val directions: String? = null,
    ) {
        companion object {
            fun of(map: Map<*, *>) = Notice(
                title = map["title"] as? String ?: "",
                text = map["text"] as? String,
                glyph = Glyph.of(map, "glyph", "glyphFont"),
                channel = map["channel"] as? String ?: "",
                end = map["end"] as? String ?: "",
                turnByTurn = map["turnByTurn"] == true,
                testDrive = map["testDrive"] == true,
                subText = map["subText"] as? String,
                detail = map["detail"] as? String,
                chip = map["chip"] as? String,
                chipGlyph = Glyph.of(map, "chipGlyph", "chipGlyphFont"),
                badge = Badge.of(map["badge"] as? Map<*, *>),
                progress = Progress.of(map["progress"] as? Map<*, *>),
                open = map["open"] as? String,
                directions = map["directions"] as? String,
            )
        }
    }

    /** A Live Update's bar: [progress] of [length], with [points] marked along it. */
    data class Progress(
        val length: Int,
        val progress: Int,
        val points: List<Int>,
        /** `RRGGBB`, the route's. */
        val color: String?,
        val tracker: Glyph?,
        val end: Glyph?,
    ) {
        companion object {
            fun of(map: Map<*, *>?): Progress? {
                val length = (map?.get("length") as? Number)?.toInt() ?: return null
                return Progress(
                    length = length,
                    progress = (map["progress"] as? Number)?.toInt() ?: 0,
                    points = (map["points"] as? List<*>)
                        ?.mapNotNull { (it as? Number)?.toInt() }
                        ?: emptyList(),
                    color = map["color"] as? String,
                    tracker = Glyph.of(map, "tracker", "trackerFont"),
                    end = Glyph.of(map, "end", "endFont"),
                )
            }
        }
    }

    companion object {
        private const val TAG = "CardinalNavigation"

        /** The extra on the intent that opens the app, saying what to open past it. */
        const val EXTRA_OPEN = "com.cardinalcarto.cardinal.navigation.OPEN"

        /** Called on End; null while no engine is there to hear it. */
        var onEnd: (() -> Unit)? = null

        private var notice: Notice? = null

        /** Whether a trip's notice is showing, or about to: a trip is under way. */
        val showing: Boolean
            get() = notice != null
        private var running: NavigationService? = null
        private var starting = false
        private var testDrive: NavigationNotification? = null

        /** Only real trips need the location service and partial wake lock. */
        fun show(context: Context, notice: Notice) {
            val previous = this.notice
            if (previous != null && previous.testDrive != notice.testDrive) hide(context)
            this.notice = notice
            if (notice.testDrive) {
                val notification = testDrive ?: NavigationNotification(context.applicationContext)
                testDrive = notification
                notification.post(TEST_DRIVE_ID, notice)
                return
            }
            val service = running
            if (service != null) {
                service.post()
                return
            }
            if (starting) return
            try {
                context.startService(Intent(context, NavigationService::class.java))
                starting = true
            } catch (e: RuntimeException) {
                // In the background, where services can't be started; the next notice
                // shown in the foreground tries again.
                NavLog.w(TAG, "Couldn't start navigation's service", e)
            }
        }

        /** Stops the service, and takes the notification away. */
        fun hide(context: Context) {
            notice = null
            if (testDrive != null) {
                context.getSystemService(NotificationManager::class.java).cancel(TEST_DRIVE_ID)
                testDrive = null
            }
            if (running != null || starting) {
                context.stopService(Intent(context, NavigationService::class.java))
            }
            // Let go of it now, rather than when it's destroyed, so a trip started right
            // after starts a service of its own.
            running = null
            starting = false
        }

        /** Posts the notification again, as after the permission to was given. */
        fun repost() {
            notice?.let { testDrive?.post(TEST_DRIVE_ID, it) }
            running?.post()
        }
    }

    private var wakeLock: PowerManager.WakeLock? = null
    private val notification by lazy { NavigationNotification(this) }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_END) {
            val end = onEnd
            end?.invoke()
            if (end == null || notice?.testDrive == true) stopSelf(startId)
            return START_NOT_STICKY
        }
        starting = false
        val notice = notice
        if (notice == null || notice.testDrive) {
            stopSelf()
            return START_NOT_STICKY
        }
        try {
            ServiceCompat.startForeground(
                this,
                NOTIFICATION_ID,
                notification.build(notice),
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_LOCATION
                } else {
                    0
                },
            )
        } catch (e: RuntimeException) {
            // Not allowed now: no location permission, or the app went to the
            // background before it started. Navigation goes on while the screen is on.
            NavLog.w(TAG, "Couldn't start navigation in the foreground", e)
            stopSelf()
            return START_NOT_STICKY
        }
        running = this
        if (wakeLock == null) {
            wakeLock = (getSystemService(Context.POWER_SERVICE) as PowerManager)
                .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "cardinal:navigation")
                .apply {
                    setReferenceCounted(false)
                    acquire()
                }
        }
        // Not restarted if the system ends it: the trip lives in the app, and went with it.
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        if (running == this) running = null
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        wakeLock?.release()
        wakeLock = null
        super.onDestroy()
    }

    private fun post() {
        notice?.let { notification.post(NOTIFICATION_ID, it) }
    }
}

/** Real and simulated guidance share the same phone and Android Auto presentation. */
private class NavigationNotification(context: Context) : ContextWrapper(context) {
    private companion object {
        const val CHANNEL_ID = "navigation"
        const val OPEN_DIRECTIONS = "directions"
    }

    private val glyphs = mutableMapOf<Triple<Glyph, Int, Int>, Bitmap>()

    fun post(id: Int, notice: NavigationService.Notice) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        getSystemService(NotificationManager::class.java)
            .notify(id, build(notice))
    }

    fun build(notice: NavigationService.Notice): Notification {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            // Quiet: speech says what's coming, through its own audio, and go mode's
            // alerts have their own channel. Created each time, which only renames it, to
            // follow the device's language. Low, not min, which a Live Update can't be.
            val channel = NotificationChannel(
                CHANNEL_ID,
                notice.channel,
                NotificationManager.IMPORTANCE_LOW,
            ).apply {
                setSound(null, null)
                enableVibration(false)
                setShowBadge(false)
                lockscreenVisibility = Notification.VISIBILITY_PUBLIC
            }
            getSystemService(NotificationManager::class.java).createNotificationChannel(channel)
        }
        val end = PendingIntent.getService(
            this,
            1,
            Intent(this, NavigationService::class.java).setAction(ACTION_END),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val builder = NotificationCompat.Builder(this, CHANNEL_ID)
            .setContentTitle(notice.title)
            .setContentText(notice.text)
            .setSubText(notice.subText)
            .setLargeIcon(
                notice.badge?.let { NoticeArt.badge(this, it) }
                    ?: notice.glyph?.let { glyph(it, largeIcon(), NoticeArt.ink(this)) },
            )
            .setCategory(NotificationCompat.CATEGORY_NAVIGATION)
            .setPriority(NotificationCompat.PRIORITY_LOW)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setSilent(true)
            .setShowWhen(false)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            // Back to the app, on go mode's screen while go mode runs.
            .setContentIntent(openIntent(this, notice.open, 0))
        if (notice.turnByTurn) {
            // The ongoing CATEGORY_NAVIGATION notice also feeds Android
            // Auto's rail. A tap returns to the car, without opening the phone.
            val openCar = CarPendingIntent.getCarApp(
                this,
                3,
                Intent(this, CardinalCarAppService::class.java),
                PendingIntent.FLAG_UPDATE_CURRENT,
            )
            builder.extend(
                CarAppExtender.Builder()
                    .setContentIntent(openCar)
                    .setImportance(NotificationManagerCompat.IMPORTANCE_LOW)
                    .build(),
            )
        }
        notice.directions?.let {
            // Turn-by-turn for the walk or ride, over go mode's screen.
            builder.addAction(0, it, openIntent(this, OPEN_DIRECTIONS, 2))
        }
        builder.addAction(0, notice.end, end)
        val chip = notice.chip
        if (chip != null && promotable()) {
            val icon = notice.chipGlyph?.let { glyph(it, smallIcon(), Color.WHITE) }
            builder
                .setSmallIcon(
                    if (icon != null) {
                        IconCompat.createWithBitmap(icon)
                    } else {
                        IconCompat.createWithResource(this, R.drawable.ic_notification)
                    },
                )
                .setRequestPromotedOngoing(true)
                .setShortCriticalText(chip)
            notice.progress?.let { builder.setStyle(progressStyle(it)) }
        } else {
            builder.setSmallIcon(R.drawable.ic_notification)
            if (notice.detail != null) {
                builder.setStyle(
                    NotificationCompat.BigTextStyle().bigText(
                        listOfNotNull(notice.text, notice.detail).joinToString("\n"),
                    ),
                )
            }
        }
        return builder.build()
    }

    /**
     * Whether a notice may be a Live Update: on Android 16 and later, where the rider
     * allows the app's.
     */
    private fun promotable(): Boolean =
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.BAKLAVA &&
            NotificationManagerCompat.from(this).canPostPromotedNotifications()

    /** [progress] as Android 16's bar: one segment in the route's color, and its points. */
    private fun progressStyle(progress: NavigationService.Progress): NotificationCompat.ProgressStyle {
        val color = NoticeArt.color(progress.color)
        val size = largeIcon()
        val ink = NoticeArt.ink(this)
        val style = NotificationCompat.ProgressStyle()
            .setStyledByProgress(true)
            .setProgressSegments(
                listOf(
                    NotificationCompat.ProgressStyle.Segment(progress.length).apply {
                        if (color != null) setColor(color)
                    },
                ),
            )
            .setProgressPoints(
                progress.points
                    .filter { it > 0 && it < progress.length }
                    .map { at ->
                        NotificationCompat.ProgressStyle.Point(at).apply {
                            if (color != null) setColor(color)
                        }
                    },
            )
            .setProgress(progress.progress.coerceIn(0, progress.length))
        progress.tracker?.let { glyph(it, size, ink) }?.let {
            style.setProgressTrackerIcon(IconCompat.createWithBitmap(it))
        }
        progress.end?.let { glyph(it, size, ink) }?.let {
            style.setProgressEndIcon(IconCompat.createWithBitmap(it))
        }
        return style
    }

    private fun largeIcon() =
        resources.getDimensionPixelSize(android.R.dimen.notification_large_icon_width)

    /** The status bar's icon size, 24 dp, which the chip's icon is drawn at. */
    private fun smallIcon() = (24 * resources.displayMetrics.density).toInt()

    /** [glyph] drawn [size] pixels square in [color], kept for the next notice. */
    private fun glyph(glyph: Glyph, size: Int, color: Int): Bitmap? {
        val key = Triple(glyph, size, color)
        glyphs[key]?.let { return it }
        return NoticeArt.glyph(this, glyph, size, color)?.also { glyphs[key] = it }
    }
}

/**
 * Back to the app as it is, from a notification, and past it to [open] if that's given
 * (`go`, go mode's screen); [request] tells one notification's from another's.
 */
fun openIntent(context: Context, open: String?, request: Int): PendingIntent =
    PendingIntent.getActivity(
        context,
        request,
        Intent(context, MainActivity::class.java)
            .setAction(Intent.ACTION_MAIN)
            .addCategory(Intent.CATEGORY_LAUNCHER)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
            .apply { if (open != null) putExtra(NavigationService.EXTRA_OPEN, open) },
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )
