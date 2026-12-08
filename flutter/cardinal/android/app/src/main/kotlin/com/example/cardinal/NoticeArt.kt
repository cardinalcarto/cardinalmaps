package com.cardinalcarto.cardinal

import android.content.Context
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.RectF
import android.graphics.Typeface

/** An icon of one of the app's icon fonts ([IconFont]), as Dart's `IconData` names it. */
data class Glyph(val codePoint: Int, val family: String) {
    companion object {
        /** The glyph a Dart map gives as [codeKey] and [fontKey]; null without one. */
        fun of(map: Map<*, *>, codeKey: String, fontKey: String): Glyph? {
            val code = (map[codeKey] as? Number)?.toInt() ?: return null
            return Glyph(code, map[fontKey] as? String ?: IconFont.CARDINAL)
        }
    }
}

/** A route's badge: its name on its color, `RRGGBB` as the feed gives them. */
data class Badge(val text: String, val color: String?, val textColor: String?) {
    companion object {
        fun of(map: Map<*, *>?): Badge? {
            val text = map?.get("text") as? String ?: return null
            return Badge(text, map["color"] as? String, map["textColor"] as? String)
        }
    }
}

/** What the notification's pictures are drawn from: glyphs, and route badges. */
object NoticeArt {
    /** The badge's color without one of the route's: the itinerary's. */
    private const val BADGE = 0xFF1F6FB5.toInt()

    /** [hex], `RRGGBB`, as a color; null if it isn't one. */
    fun color(hex: String?): Int? {
        if (hex == null || hex.length != 6) return null
        return hex.toLongOrNull(16)?.let { (0xFF000000 or it).toInt() }
    }

    /** The shade's text color: white in the device's dark theme, near black otherwise. */
    fun ink(context: Context): Int {
        val night = context.resources.configuration.uiMode and
            Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES
        return if (night) Color.WHITE else Color.argb(0xDE, 0, 0, 0)
    }

    /** [glyph] in a square of [size] pixels, in [color]. */
    fun glyph(context: Context, glyph: Glyph, size: Int, color: Int): Bitmap? =
        IconFont.draw(context, glyph.codePoint, size, color, glyph.family)

    /**
     * [badge] at the notification's large-icon size: a rounded square of the route's
     * color, its name across it in the route's text color, smaller for a longer name.
     */
    fun badge(context: Context, badge: Badge): Bitmap {
        val size = context.resources.getDimensionPixelSize(
            android.R.dimen.notification_large_icon_width,
        )
        val bitmap = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(bitmap)
        val background = color(badge.color)
        val fill = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = background ?: BADGE }
        val radius = size * 0.22f
        canvas.drawRoundRect(RectF(0f, 0f, size.toFloat(), size.toFloat()), radius, radius, fill)
        val text = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            // Dart has made the route's text color read on its color
            // (`readableTextColor`); white on ours.
            color = background?.let { color(badge.textColor) } ?: Color.WHITE
            typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
            textAlign = Paint.Align.CENTER
            textSize = size * 0.5f
        }
        // Narrowed to fit, as a long name like "Link" or "Swift Blue" must.
        val room = size * 0.84f
        val width = text.measureText(badge.text)
        if (width > room) text.textSize *= room / width
        val metrics = text.fontMetrics
        canvas.drawText(
            badge.text,
            size / 2f,
            size / 2f - (metrics.ascent + metrics.descent) / 2f,
            text,
        )
        return bitmap
    }
}
