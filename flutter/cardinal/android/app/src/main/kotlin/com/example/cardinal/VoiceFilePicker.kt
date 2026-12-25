package com.cardinalcarto.cardinal

import android.content.Context
import android.media.AudioFormat
import android.media.MediaCodec
import android.media.MediaExtractor
import android.media.MediaFormat
import android.net.Uri
import android.os.SystemClock
import java.nio.ByteBuffer
import java.nio.ByteOrder

internal fun readVoiceFile(app: Context, uri: Uri): Map<String, Any> {
    // A document provider may offer only part of a backing file.
    return app.contentResolver.openAssetFileDescriptor(uri, "r")!!.use { fd ->
        val source = MediaExtractor()
        try {
            source.setDataSource(fd)
            decodeClip(source)
        } finally {
            source.release()
        }
    }
}

/** Stop at eight seconds of decoded frames, regardless of the file's declared length. */
private fun decodeClip(source: MediaExtractor): Map<String, Any> {
    val track = (0 until source.trackCount).first {
        source.getTrackFormat(it).getString(MediaFormat.KEY_MIME)?.startsWith("audio/") == true
    }
    source.selectTrack(track)
    val format = source.getTrackFormat(track)
    val decoder = MediaCodec.createDecoderByType(format.getString(MediaFormat.KEY_MIME)!!)
    try {
        decoder.configure(format, null, null, 0)
        decoder.start()
        val info = MediaCodec.BufferInfo()
        val clip = MonoClip()
        var ended = false
        val deadline = SystemClock.elapsedRealtime() + 30_000
        while (!clip.full) {
            check(SystemClock.elapsedRealtime() < deadline)
            if (!ended) {
                val input = decoder.dequeueInputBuffer(1_000)
                if (input >= 0) {
                    val size = source.readSampleData(decoder.getInputBuffer(input)!!, 0)
                    if (size < 0) {
                        decoder.queueInputBuffer(input, 0, 0, 0, MediaCodec.BUFFER_FLAG_END_OF_STREAM)
                        ended = true
                    } else {
                        decoder.queueInputBuffer(input, 0, size, source.sampleTime, 0)
                        source.advance()
                    }
                }
            }
            val output = decoder.dequeueOutputBuffer(info, 1_000)
            if (output < 0) continue
            try {
                if (info.size > 0 && info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG == 0) {
                    // getOutputBuffer sets position and limit to the valid range.
                    clip.append(decoder.getOutputBuffer(output)!!, decoder.getOutputFormat(output))
                }
            } finally {
                decoder.releaseOutputBuffer(output, false)
            }
            if (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) break
        }
        return clip.result()
    } finally {
        decoder.release()
    }
}

private class MonoClip {
    private var rate = 0
    private var samples = FloatArray(0)
    private var count = 0
    val full get() = rate != 0 && count == samples.size

    fun append(buffer: ByteBuffer, format: MediaFormat) {
        val sampleRate = format.getInteger(MediaFormat.KEY_SAMPLE_RATE)
        val channels = format.getInteger(MediaFormat.KEY_CHANNEL_COUNT)
        require(channels in 1..8 && sampleRate in 8000..192000)
        if (rate == 0) {
            rate = sampleRate
            samples = FloatArray(rate * 8)
        }
        require(rate == sampleRate)
        val encoding = if (format.containsKey(MediaFormat.KEY_PCM_ENCODING)) {
            format.getInteger(MediaFormat.KEY_PCM_ENCODING)
        } else AudioFormat.ENCODING_PCM_16BIT
        val bytes = when (encoding) {
            AudioFormat.ENCODING_PCM_16BIT -> 2
            AudioFormat.ENCODING_PCM_FLOAT -> 4
            else -> error("Unsupported PCM")
        }
        buffer.order(ByteOrder.nativeOrder())
        val frames = minOf(buffer.remaining() / (channels * bytes), samples.size - count)
        repeat(frames) {
            var sum = 0f
            repeat(channels) {
                sum += if (bytes == 2) buffer.short / 32768f else buffer.float
            }
            require(sum.isFinite())
            samples[count++] = (sum / channels).coerceIn(-1f, 1f)
        }
    }

    fun result(): Map<String, Any> {
        require(count > 0)
        return mapOf("sampleRate" to rate, "samples" to if (full) samples else samples.copyOf(count))
    }
}
