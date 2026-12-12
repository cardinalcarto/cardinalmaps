package com.cardinalcarto.cardinal

import android.util.Log

/**
 * The app's log: each line goes to logcat as [Log] writes it, and to [sink] too, which
 * the app's engine sets to pass it to Dart for the trip's session log (`cardinal/log`,
 * see [AppEngine]).
 *
 * Callable from any thread; [sink] is called on the thread that logs. Without a
 * throwable, a line is logged as [Log]'s two-argument methods log it.
 */
object NavLog {
    /** Takes each line's level (`debug`, `info`, `warning`, `error`) and text; or null. */
    @Volatile
    var sink: ((level: String, message: String) -> Unit)? = null

    fun d(tag: String, message: String, throwable: Throwable? = null) {
        if (throwable == null) Log.d(tag, message) else Log.d(tag, message, throwable)
        pass("debug", tag, message, throwable)
    }

    fun i(tag: String, message: String, throwable: Throwable? = null) {
        if (throwable == null) Log.i(tag, message) else Log.i(tag, message, throwable)
        pass("info", tag, message, throwable)
    }

    fun w(tag: String, message: String, throwable: Throwable? = null) {
        if (throwable == null) Log.w(tag, message) else Log.w(tag, message, throwable)
        pass("warning", tag, message, throwable)
    }

    fun e(tag: String, message: String, throwable: Throwable? = null) {
        if (throwable == null) Log.e(tag, message) else Log.e(tag, message, throwable)
        pass("error", tag, message, throwable)
    }

    private fun pass(level: String, tag: String, message: String, throwable: Throwable?) {
        val sink = sink ?: return
        val text = if (throwable == null) {
            "$tag: $message"
        } else {
            "$tag: $message\n" + Log.getStackTraceString(throwable)
        }
        sink(level, text)
    }
}
