package com.cardinalcarto.cardinal

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.widget.Toast
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel
import kotlin.concurrent.thread

/** One temporary document grant, used only for the request that opened the picker. */
class DocumentPicker(
    private val app: Context,
    messenger: BinaryMessenger,
    private val activity: () -> Activity?,
) {
    companion object {
        const val VOICE = 0x5646
        const val SAVED_PLACES = 0x5350
        private const val SAVED_REQUEST = "cardinal.documentRequest"
    }

    private class Request(
        val code: Int,
        val result: MethodChannel.Result,
        val useDocument: (Uri) -> Any,
    )

    private val voice = MethodChannel(messenger, "cardinal/speech/audio_file")
    private val saved = MethodChannel(messenger, "cardinal/saved/export")
    private val main = Handler(Looper.getMainLooper())
    private var owner: Activity? = null
    private var pending: Request? = null
    private var requestId: Long? = null
    val awaitingRecreation get() = requestId != null && owner == null

    // A task dismissed from Recents while the picker is up may never come back.
    private val abandon = Runnable {
        cancel()
        AppEngine.destroyIfIdle()
    }

    init {
        voice.setMethodCallHandler { call, result ->
            if (call.method != "pick") {
                result.notImplemented()
            } else {
                val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).setType("audio/*")
                launch(intent, Request(VOICE, result) { uri -> readVoiceFile(app, uri) })
            }
        }
        saved.setMethodCallHandler { call, result ->
            val bytes = call.arguments as? ByteArray
            if (call.method != "save") {
                result.notImplemented()
            } else if (bytes == null || bytes.isEmpty()) {
                result.error("invalid_export", null, null)
            } else {
                val intent = Intent(Intent.ACTION_CREATE_DOCUMENT)
                    .setType("application/json")
                    .putExtra(Intent.EXTRA_TITLE, "cardinal-saved-places.json")
                launch(intent, Request(SAVED_PLACES, result) { uri ->
                    checkNotNull(app.contentResolver.openOutputStream(uri)).use { it.write(bytes) }
                    true
                })
            }
        }
    }

    private fun launch(intent: Intent, request: Request) {
        val screen = activity()
        if (screen == null || pending != null) {
            request.result.error("unavailable", null, null)
            return
        }
        try {
            screen.startActivityForResult(intent.addCategory(Intent.CATEGORY_OPENABLE), request.code)
            owner = screen
            requestId = SystemClock.elapsedRealtimeNanos()
            pending = request
        } catch (_: RuntimeException) {
            request.result.error("unavailable", null, null)
        }
    }

    // "Don't keep activities" destroys the caller while DocumentsUI is in front.
    // Persist only a correlation ID. The consent, data and reply stay in the live engine.
    fun saveRequest(screen: Activity, state: Bundle) {
        if (owner === screen) requestId?.let { state.putLong(SAVED_REQUEST, it) }
    }

    fun activityGone(screen: Activity) {
        if (owner !== screen) return
        owner = null
        if (screen.isFinishing) cancel()
        else main.postDelayed(abandon, 10 * 60_000L)
    }

    fun activityCreated(screen: Activity, state: Bundle?) {
        if (!awaitingRecreation) return
        main.removeCallbacks(abandon)
        if (state?.getLong(SAVED_REQUEST) == requestId) owner = screen
        else cancel()
    }

    private fun cancel() {
        requestId = null
        val request = pending
        pending = null
        request?.result?.success(null)
    }

    fun dispose() {
        main.removeCallbacks(abandon)
        voice.setMethodCallHandler(null)
        saved.setMethodCallHandler(null)
        requestId = null
        pending = null
        owner = null
    }

    fun picked(screen: Activity, requestCode: Int, code: Int, uri: Uri?) {
        val request = pending
        if (owner !== screen || request == null || request.code != requestCode) {
            // The process died or the task expired. Never use a document without
            // the original Dart request and its consent.
            if (code == Activity.RESULT_OK) {
                val message = if (requestCode == VOICE) "Voice import interrupted. Choose the file again."
                    else "Saved places export interrupted. Export again."
                Toast.makeText(screen, message, Toast.LENGTH_LONG).show()
            }
            return
        }
        owner = null
        requestId = null
        if (code != Activity.RESULT_OK) {
            cancel()
            return
        }
        thread(name = "Cardinal document") {
            val value = try {
                require(uri != null && uri.scheme == "content")
                request.useDocument(uri)
            } catch (_: Exception) {
                null
            }
            main.post {
                if (pending === request) {
                    pending = null
                    if (value == null) {
                        val error = if (requestCode == VOICE) "invalid_audio" else "write_failed"
                        request.result.error(error, null, null)
                    } else {
                        request.result.success(value)
                    }
                }
            }
        }
    }
}
