package com.cardinalcarto.cardinal

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Typeface
import io.flutter.FlutterInjector

/**
 * Draws icons from the app's icon fonts, among Flutter's assets, so the notification and
 * a car's screen show the icons the phone's screen does: the app's own
 * (`CardinalIcons.ttf`, the maneuvers), and Material's, which Flutter bundles, trimmed
 * to the icons Dart uses (the vehicles, the walker).
 *
 * A font is named by its Flutter family, as Dart's `IconData.fontFamily` has it.
 */
object IconFont {
    private const val TAG = "CardinalIcons"

    /** The app's own icon font's family. */
    const val CARDINAL = "CardinalIcons"

    /** Material's icon font's family. */
    const val MATERIAL = "MaterialIcons"

    private val assets = mapOf(
        CARDINAL to "assets/fonts/CardinalIcons.ttf",
        MATERIAL to "fonts/MaterialIcons-Regular.otf",
    )

    private val typefaces = mutableMapOf<String, Typeface?>()

    /**
     * The icon at [codePoint] of [family]'s font, centered in a square of [size] pixels,
     * in [color]; null if the font is unknown or can't be loaded.
     */
    fun draw(
        context: Context,
        codePoint: Int,
        size: Int,
        color: Int,
        family: String = CARDINAL,
    ): Bitmap? {
        val typeface = typeface(context, family) ?: return null
        val bitmap = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
        val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            this.typeface = typeface
            textSize = size * 0.9f
            textAlign = Paint.Align.CENTER
            this.color = color
        }
        val metrics = paint.fontMetrics
        Canvas(bitmap).drawText(
            String(Character.toChars(codePoint)),
            size / 2f,
            size / 2f - (metrics.ascent + metrics.descent) / 2f,
            paint,
        )
        return bitmap
    }

    private fun typeface(context: Context, family: String): Typeface? {
        if (family in typefaces) return typefaces[family]
        val asset = assets[family]
        val typeface = if (asset == null) {
            NavLog.w(TAG, "No icon font for $family")
            null
        } else {
            try {
                val key = FlutterInjector.instance().flutterLoader().getLookupKeyForAsset(asset)
                Typeface.createFromAsset(context.assets, key)
            } catch (e: RuntimeException) {
                NavLog.w(TAG, "Couldn't load the icon font $family", e)
                null
            }
        }
        typefaces[family] = typeface
        return typeface
    }
}
