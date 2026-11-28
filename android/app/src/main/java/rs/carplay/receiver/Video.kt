package rs.carplay.receiver

import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.os.SystemClock
import android.util.Log
import android.view.Surface
import java.nio.ByteBuffer
import java.util.concurrent.CountDownLatch
import java.util.concurrent.LinkedBlockingDeque
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong

/**
 * Decodes the CarPlay screen with `MediaCodec` onto the CarPlay activity's surface. Everything
 * happens on one thread fed by a queue: configuration, surfaces coming and going, frames. When
 * there is no surface, frames are dropped. The phone sends a key frame only when asked
 * (`forceKeyFrame`), so a decoder that starts over (a new surface, a new configuration) asks
 * at once and again until a key frame arrives, and is given no other frame until then
 * ([KeyFrameRequests]).
 */
object Video {
    private const val TAG = "carplay-video"
    private const val MAX_QUEUED_FRAMES = 30
    private const val HEVC = "video/hevc"

    /** How long [setSurface] with null waits for the decoder to let go of the old surface. */
    private const val DETACH_TIMEOUT_MS = 1_000L

    /** How often a decoder with frames still inside is drained. */
    private const val DRAIN_MS = 5L

    /** How long a frame waits for a decoder input buffer, and how often output is drained meanwhile. */
    private const val INPUT_WAIT_MS = 20L
    private const val INPUT_POLL_US = 2_000L

    private sealed interface Message
    private class Config(val mime: String, val csd0: ByteArray, val csd1: ByteArray?, val width: Int, val height: Int) : Message {
        override fun equals(other: Any?): Boolean = other is Config && mime == other.mime &&
            width == other.width && height == other.height && csd0.contentEquals(other.csd0) &&
            (csd1 ?: ByteArray(0)).contentEquals(other.csd1 ?: ByteArray(0))

        override fun hashCode(): Int = csd0.contentHashCode()
    }
    private class Frame(val data: ByteArray, val ptsUs: Long) : Message
    private class SurfaceChanged(val surface: Surface?, val done: CountDownLatch? = null) : Message {
        /** Changes not yet taken come out newest first (see [queue]); only the newest counts. */
        val order = surfaceChanges.incrementAndGet()
    }
    private data object Stop : Message

    /**
     * Surface changes go to the front: the decoder must let go of a destroyed surface first.
     * Two of them waiting there come out the wrong way round, newest first.
     */
    private val queue = LinkedBlockingDeque<Message>()
    private val surfaceChanges = AtomicLong()
    private val keyFrames = KeyFrameRequests()
    private val thread = Thread({ loop() }, "carplay-decoder").apply {
        isDaemon = true
        start()
    }

    /** The configured screen size, for laying out the view; 0 when unknown. */
    @Volatile var width = 0
        private set

    @Volatile var height = 0
        private set

    fun configure(mime: String, csd0: ByteArray, csd1: ByteArray?, width: Int, height: Int) {
        this.width = width
        this.height = height
        queue.offer(Config(mime, csd0, csd1, width, height))
        AppState.update { it.copy(video = true) }
    }

    fun frame(data: ByteArray, ptsUs: Long) {
        if (queue.size > MAX_QUEUED_FRAMES) {
            // Behind: drop this one and let the phone send a fresh key frame.
            if (keyFrames.dropped(SystemClock.elapsedRealtime())) {
                Log.i(TAG, "decoder behind (${queue.size} queued); dropping frames and asking for a key frame")
                Native.requestKeyFrame()
            }
            return
        }
        queue.offer(Frame(data, ptsUs))
    }

    /**
     * The CarPlay view's surface, or null when it goes. Null waits (up to [DETACH_TIMEOUT_MS])
     * until the decoder has stopped drawing on the old surface: `SurfaceHolder.Callback`
     * requires that before `surfaceDestroyed` returns.
     */
    fun setSurface(surface: Surface?) {
        if (surface != null) {
            queue.offerFirst(SurfaceChanged(surface))
            return
        }
        val done = CountDownLatch(1)
        queue.offerFirst(SurfaceChanged(null, done))
        if (!done.await(DETACH_TIMEOUT_MS, TimeUnit.MILLISECONDS)) Log.w(TAG, "the decoder did not let go of the surface in time")
    }

    fun stop() {
        queue.offer(Stop)
        AppState.update { it.copy(video = false) }
    }

    private var config: Config? = null
    private var surface: Surface? = null

    /** [SurfaceChanged.order] of the change [surface] comes from. */
    private var surfaceOrder = 0L
    private var codec: MediaCodec? = null
    private val info = MediaCodec.BufferInfo()
    private val inFlight = InFlight()

    /**
     * How long to wait for a message, or null for as long as it takes: a decoder with frames
     * still inside is drained every [DRAIN_MS], and one waiting for a key frame wakes when the
     * next request is due; otherwise there is nothing to do until a message comes.
     */
    private fun waitMs(now: Long): Long? = when {
        codec == null -> null
        inFlight.pending(now) -> DRAIN_MS
        else -> keyFrames.dueIn(now)
    }

    private fun loop() {
        while (true) {
            val wait = waitMs(SystemClock.elapsedRealtime())
            val message = if (wait == null) queue.take() else queue.poll(wait, TimeUnit.MILLISECONDS)
            try {
                when (message) {
                    is Config -> {
                        if (message != config) {
                            config = message
                            restart()
                        }
                    }
                    is SurfaceChanged -> try {
                        // An older change taken after a newer one (a surface that went, or one
                        // replaced since) is out of date.
                        if (message.order > surfaceOrder) {
                            surfaceOrder = message.order
                            val next = message.surface?.takeIf { it.isValid }
                            // surfaceChanged follows every surfaceCreated and every resize, with
                            // the same surface: a decoder already drawing on it keeps going
                            // (starting over would lose the picture until the next key frame).
                            if (next !== surface || codec == null) {
                                surface = next
                                restart()
                            }
                        }
                    } finally {
                        message.done?.countDown()
                    }
                    is Frame -> feed(message)
                    Stop -> {
                        config = null
                        release()
                    }
                    null -> {}
                }
                drain()
                if (codec != null && keyFrames.poll(SystemClock.elapsedRealtime())) {
                    Log.i(TAG, "no key frame yet; asking the phone again")
                    Native.requestKeyFrame()
                }
            } catch (e: Exception) {
                Log.w(TAG, "decoder error; restarting", e)
                release()
                // A decoder that starts asks for a key frame itself.
                runCatching { restart() }
            }
        }
    }

    /** Starts the decoder over; [askForKeyFrame] false when one is in hand already. */
    private fun restart(askForKeyFrame: Boolean = true) {
        release()
        val config = config ?: return
        val surface = surface ?: return
        val decoder = MediaCodec.createDecoderByType(config.mime)
        val lowLatency = DecoderQuirks.lowLatency(decoder.name, config.mime)
        val format = MediaFormat.createVideoFormat(config.mime, config.width, config.height).apply {
            setByteBuffer("csd-0", ByteBuffer.wrap(config.csd0))
            config.csd1?.let { setByteBuffer("csd-1", ByteBuffer.wrap(it)) }
            setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxOf(config.width * config.height, 1 shl 20))
            setInteger(MediaFormat.KEY_PRIORITY, 0)
            if (Build.VERSION.SDK_INT >= 30 && lowLatency.standardKey) setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            for (key in lowLatency.vendorKeys) setInteger(key, 1)
        }
        try {
            try {
                decoder.configure(format, surface, null, 0)
            } catch (e: Exception) {
                // Some decoders reject the low-latency key; try once without it.
                Log.w(TAG, "configure failed, retrying without low latency", e)
                if (Build.VERSION.SDK_INT >= 30) format.removeKey(MediaFormat.KEY_LOW_LATENCY)
                decoder.configure(format, surface, null, 0)
            }
            decoder.start()
        } catch (e: Exception) {
            // Not kept, so released here: a leaked decoder holds one of the few hardware
            // decoder instances a device has.
            runCatching { decoder.release() }
            throw e
        }
        codec = decoder
        Log.i(
            TAG,
            "decoder ${decoder.name} for ${config.mime} ${config.width}x${config.height}" +
                (lowLatency.describe()?.let { " ($it)" } ?: ""),
        )
        // The frames still coming continue a picture this decoder never saw.
        keyFrames.restarted(SystemClock.elapsedRealtime(), asked = askForKeyFrame)
        if (askForKeyFrame) Native.requestKeyFrame()
    }

    private fun release() {
        codec?.let {
            runCatching { it.stop() }
            runCatching { it.release() }
        }
        codec = null
        inFlight.reset()
        keyFrames.idle()
    }

    private fun feed(frame: Frame) {
        var codec = codec ?: return
        val hevc = config?.mime == HEVC
        var key = keyFrames.waiting && KeyFrameRequests.isKeyFrame(frame.data, hevc)
        // Until its first key frame (asked for when it started), a decoder gets nothing else: the
        // frames before it refer to pictures the decoder never had. The emulator's
        // c2.goldfish.h264.decoder keeps such frames without giving their input buffers back,
        // until it has none left for the key frame (KeyFrameRequests.skips).
        if (!key && keyFrames.skips(SystemClock.elapsedRealtime())) return
        var index = inputBuffer(codec)
        if (index < 0 && keyFrames.startsOver && (key || KeyFrameRequests.isKeyFrame(frame.data, hevc))) {
            // A key frame needs no earlier frame, so a decoder with no input buffer free for one
            // starts over with it instead of dropping it. Dropped, it would be asked for again
            // and again: the emulator's decoder, given frames once no key frame had come within
            // those 3 s, kept every input buffer and dropped each key frame after. Only once
            // the decoder has taken a frame: one that has taken none would do no better started
            // over, and every key frame would start it over again.
            Log.i(TAG, "no decoder input buffer free for a key frame; starting the decoder over with it")
            restart(askForKeyFrame = false)
            codec = this.codec ?: return
            key = true
            index = inputBuffer(codec)
        }
        if (index < 0) {
            if (keyFrames.dropped(SystemClock.elapsedRealtime())) {
                Log.i(TAG, "no decoder input buffer free; dropping a frame and asking for a key frame")
                Native.requestKeyFrame()
            }
            return
        }
        val buffer = codec.getInputBuffer(index) ?: return
        buffer.clear()
        if (frame.data.size > buffer.capacity()) {
            codec.queueInputBuffer(index, 0, 0, frame.ptsUs, 0)
            Log.w(TAG, "frame of ${frame.data.size} bytes does not fit")
            // The frames after it refer to it; a key frame dropped here is still awaited.
            if (keyFrames.dropped(SystemClock.elapsedRealtime())) Native.requestKeyFrame()
            return
        }
        buffer.put(frame.data)
        codec.queueInputBuffer(index, 0, frame.data.size, frame.ptsUs, 0)
        keyFrames.fed()
        val now = SystemClock.elapsedRealtime()
        inFlight.queued(frame.ptsUs, now)
        if (key) {
            keyFrames.received(now)?.let { (ms, asks) -> Log.i(TAG, "key frame $ms ms after the decoder started (asked $asks times)") }
        }
    }

    /**
     * An input buffer of [codec], or a negative value when none came within [INPUT_WAIT_MS].
     * Output is drained meanwhile: a decoder may give an input buffer back only once the
     * picture made from it has been taken (the emulator's c2.goldfish.h264.decoder does).
     */
    private fun inputBuffer(codec: MediaCodec): Int {
        val until = SystemClock.elapsedRealtime() + INPUT_WAIT_MS
        while (true) {
            drain()
            val index = codec.dequeueInputBuffer(INPUT_POLL_US)
            if (index >= 0 || SystemClock.elapsedRealtime() >= until) return index
        }
    }

    private fun drain() {
        val codec = codec ?: return
        while (true) {
            val index = codec.dequeueOutputBuffer(info, 0)
            if (index >= 0) {
                inFlight.released(info.presentationTimeUs)
                codec.releaseOutputBuffer(index, true)
            } else {
                return
            }
        }
    }

    /** For tests and logs. */
    override fun toString(): String = "Video(${width}x$height, thread=${thread.name})"
}

/**
 * When to ask the phone for a key frame (`forceKeyFrame`); it sends one only when asked. A
 * decoder that starts over asks at once ([restarted]) and again every [retryMs] until a key
 * frame reaches it ([received]), at most [MAX_ASKS] times (a stream that refreshes without key
 * frames would never end the wait). Frames dropped or refused by the decoder ([dropped]) ask
 * at most once per [retryMs]. Times are milliseconds on a monotonic clock. Thread-safe: frames
 * are dropped on the receiver's thread, the rest happens on the decoder's.
 */
class KeyFrameRequests(private val retryMs: Long = RETRY_MS) {
    private var last: Long? = null
    private var since: Long? = null
    private var asks = 0
    private var taken = false

    /** A started decoder waits for its first key frame. */
    @get:Synchronized
    val waiting: Boolean get() = since != null

    /**
     * Whether a key frame that finds no decoder input buffer free starts the decoder over with
     * it: only once the decoder has taken a frame ([fed]) since it started. A decoder that takes
     * none would be started over by every key frame, a request for one every [retryMs].
     */
    @get:Synchronized
    val startsOver: Boolean get() = taken

    /**
     * A decoder started, and asked for a key frame now ([asked] false: it has one in hand; the
     * next request is due [retryMs] later all the same).
     */
    @Synchronized
    fun restarted(now: Long, asked: Boolean = true) {
        since = now
        last = now
        asks = if (asked) 1 else 0
        taken = false
    }

    /** The decoder took a frame. */
    @Synchronized
    fun fed() {
        taken = true
    }

    /** Whether to ask again now: the decoder still waits, and the last request is [retryMs] old. */
    @Synchronized
    fun poll(now: Long): Boolean {
        val previous = last
        if (since == null || asks >= MAX_ASKS || (previous != null && now - previous < retryMs)) return false
        last = now
        asks++
        return true
    }

    /** Milliseconds until [poll] asks again (0: now), or null when it will not ask. */
    @Synchronized
    fun dueIn(now: Long): Long? {
        if (since == null || asks >= MAX_ASKS) return null
        val previous = last ?: return 0
        return (previous + retryMs - now).coerceAtLeast(0)
    }

    /**
     * Whether a frame that is not a key frame is kept from the decoder now: it waits for its
     * first key frame, while it is still asking for one ([MAX_ASKS] requests [retryMs] apart,
     * and [retryMs] for the last answer). A stream that refreshes without key frames reaches
     * the decoder after that.
     */
    @Synchronized
    fun skips(now: Long): Boolean {
        val start = since ?: return false
        return now - start < MAX_ASKS * retryMs
    }

    /** A key frame reached the decoder: the wait in ms and the number of requests, once per start. */
    @Synchronized
    fun received(now: Long): Pair<Long, Int>? {
        val start = since ?: return null
        since = null
        return (now - start) to asks
    }

    /** Frames were dropped: whether to ask now. */
    @Synchronized
    fun dropped(now: Long): Boolean {
        val previous = last
        if (previous != null && now - previous < retryMs) return false
        last = now
        return true
    }

    /** The decoder is gone: nothing to wait for. */
    @Synchronized
    fun idle() {
        since = null
    }

    companion object {
        const val RETRY_MS = 500L
        const val MAX_ASKS = 6

        /**
         * Whether an Annex-B access unit holds a key frame: an IDR slice (H.264 NAL type 5) or
         * an IRAP picture (HEVC NAL types 16 to 21).
         */
        fun isKeyFrame(data: ByteArray, hevc: Boolean): Boolean {
            var i = 0
            while (i + 3 < data.size) {
                if (data[i].toInt() == 0 && data[i + 1].toInt() == 0 && data[i + 2].toInt() == 1) {
                    val header = data[i + 3].toInt() and 0xFF
                    val key = if (hevc) ((header shr 1) and 0x3F) in 16..21 else (header and 0x1F) == 5
                    if (key) return true
                    i += 3
                } else {
                    i++
                }
            }
            return false
        }
    }
}
