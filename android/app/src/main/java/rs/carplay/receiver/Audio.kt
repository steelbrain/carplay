package rs.carplay.receiver

import android.annotation.SuppressLint
import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaFormat
import android.media.MediaRecorder
import android.os.Build
import android.os.SystemClock
import android.util.Log
import java.nio.ByteBuffer
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * The phone's audio streams: PCM straight into an `AudioTrack`, AAC and Opus through a
 * `MediaCodec` decoder first. Each stream has its own thread, so a slow one never holds up
 * the others or the video.
 *
 * Every stream plays a little behind the network, by a cushion that adapts to the link: Rust
 * decides per packet (`crates/carplay-android/src/playout.rs`, the same logic as Linux) from
 * the packet's RTP timestamp, its decoded PCM and how much audio the `AudioTrack` still holds.
 * The app writes silence first or drops the packet when told.
 */
object Audio {
    private const val TAG = "carplay-audio"
    private val streams = ConcurrentHashMap<Long, Stream>()

    @Volatile private var duckGain = 1f

    /** The output mixer's period in microseconds, as Android reports it (0 if unknown). */
    @Volatile private var periodUs = 0L

    /** Reads the device's output period once; call before streams open. */
    fun init(context: Context) {
        val manager = context.getSystemService(AudioManager::class.java) ?: return
        val frames = manager.getProperty(AudioManager.PROPERTY_OUTPUT_FRAMES_PER_BUFFER)?.toLongOrNull() ?: return
        val rate = manager.getProperty(AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE)?.toLongOrNull() ?: return
        if (frames > 0 && rate > 0) periodUs = frames * 1_000_000 / rate
    }

    fun open(
        stream: Long,
        mime: String,
        sampleRate: Int,
        channels: Int,
        csd: List<ByteArray>,
        audioType: String,
        streamType: Int,
        duckable: Boolean,
        clockRate: Int,
        cushionMinMs: Int,
        cushionMaxMs: Int,
    ) {
        streams.remove(stream)?.close()
        val s = Stream(
            stream, mime, sampleRate, channels, csd, usage(audioType, streamType), duckable,
            Native.playoutOpen(stream, audioType, cushionMinMs, cushionMaxMs, clockRate), cushionMinMs, cushionMaxMs,
        )
        streams[stream] = s
        if (duckable) s.setGain(duckGain)
    }

    fun packet(stream: Long, data: ByteArray, timestamp: Int) {
        streams[stream]?.queue?.offer(Packet(data, timestamp))
    }

    fun close(stream: Long?) {
        if (stream == null) {
            streams.keys.toList().forEach { streams.remove(it)?.close() }
            duckGain = 1f
        } else {
            streams.remove(stream)?.close()
        }
    }

    fun duck(gain: Float) {
        duckGain = gain
        streams.values.filter { it.duckable }.forEach { it.setGain(gain) }
    }

    /** CarPlay audio type and stream type to an Android usage. */
    fun usage(audioType: String, streamType: Int): Int = when {
        audioType == "telephony" -> AudioAttributes.USAGE_VOICE_COMMUNICATION
        audioType == "speechRecognition" -> AudioAttributes.USAGE_ASSISTANT
        audioType == "alert" -> AudioAttributes.USAGE_NOTIFICATION_EVENT
        streamType == 101 -> AudioAttributes.USAGE_ASSISTANCE_NAVIGATION_GUIDANCE
        else -> AudioAttributes.USAGE_MEDIA
    }

    private class Packet(val data: ByteArray, val timestamp: Int)

    /**
     * An `AudioTrack` and what has been written to it, so the playout knows how much is still
     * queued. Streaming tracks start only once their start threshold is reached, which is the
     * whole buffer by default; the buffer is sized for the largest cushion, so the threshold
     * goes down to the smallest one (Android 12 and later), or the buffer is held at that size
     * until playback starts (Android 10 and 11).
     */
    private class Output(val track: AudioTrack, val rate: Int, val channels: Int, private val capacity: Int) {
        private var written = 0L
        private var growPending = false
        private val silence = ByteArray(SILENCE_CHUNK)
        val frameBytes = 2 * channels

        fun holdStartAt(frames: Int) {
            if (Build.VERSION.SDK_INT >= 31) {
                track.setStartThresholdInFrames(frames.coerceIn(1, capacity))
            } else {
                track.setBufferSizeInFrames(frames.coerceIn(1, capacity))
                growPending = true
            }
        }

        /** Audio written and not yet played, in microseconds. */
        fun queuedUs(): Long {
            val head = track.playbackHeadPosition
            if (growPending && head != 0) {
                track.setBufferSizeInFrames(capacity)
                growPending = false
            }
            return PlayoutFrames.queuedUs(written, head, rate)
        }

        fun write(data: ByteArray, length: Int) {
            var offset = 0
            while (offset < length) {
                val n = track.write(data, offset, length - offset)
                if (n <= 0) break
                offset += n
            }
            written += offset / frameBytes
        }

        fun writeSilence(us: Long) {
            var bytes = PlayoutFrames.frames(us, rate) * frameBytes
            while (bytes > 0) {
                val n = minOf(bytes, silence.size.toLong()).toInt()
                write(silence, n)
                bytes -= n
            }
        }
    }

    private class Stream(
        val id: Long,
        val mime: String,
        val sampleRate: Int,
        val channels: Int,
        val csd: List<ByteArray>,
        val usage: Int,
        val duckable: Boolean,
        private val playout: Long,
        private val cushionMinMs: Int,
        private val cushionMaxMs: Int,
    ) {
        val queue = LinkedBlockingQueue<Packet>(256)
        private val closed = AtomicBoolean(false)
        @Volatile private var track: AudioTrack? = null
        @Volatile private var gain = 1f
        private val thread = Thread({ run() }, "carplay-audio-$id").apply { start() }

        fun setGain(value: Float) {
            gain = value
            track?.setVolume(value)
        }

        fun close() {
            closed.set(true)
            thread.interrupt()
        }

        /**
         * A track that holds the largest cushion plus its margin (the playout's hard cap: a
         * third more, at least two packets) and some room for a packet being written.
         */
        private fun makeTrack(rate: Int, channelCount: Int): Output {
            val mask = if (channelCount == 1) AudioFormat.CHANNEL_OUT_MONO else AudioFormat.CHANNEL_OUT_STEREO
            val min = AudioTrack.getMinBufferSize(rate, mask, AudioFormat.ENCODING_PCM_16BIT)
            val frames = PlayoutFrames.bufferFrames(rate, cushionMaxMs, min / (2 * channelCount))
            val t = AudioTrack.Builder()
                .setAudioAttributes(AudioAttributes.Builder().setUsage(usage).build())
                .setAudioFormat(
                    AudioFormat.Builder()
                        .setSampleRate(rate)
                        .setChannelMask(mask)
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .build(),
                )
                .setBufferSizeInBytes(frames * 2 * channelCount)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .build()
            // Kept at once, so the stream's end releases it even if starting it fails.
            track = t
            val out = Output(t, rate, channelCount, t.bufferSizeInFrames)
            out.holdStartAt(PlayoutFrames.frames(cushionMinMs * 1000L, rate).toInt())
            t.setVolume(gain)
            t.play()
            Native.playoutDevice(playout, periodUs)
            return out
        }

        private fun run() {
            try {
                if (mime == "audio/raw") runPcm() else runDecoder()
            } catch (_: InterruptedException) {
                // Closed.
            } catch (e: Exception) {
                Log.w(TAG, "stream $id ($mime) failed", e)
            } finally {
                track?.let {
                    runCatching { it.stop() }
                    it.release()
                }
                track = null
                Native.playoutClose(playout)
            }
        }

        /** Writes one decoded packet as the playout says: as it is, after silence, or not at all. */
        private fun play(out: Output, pcm: ByteArray, length: Int, timestamp: Int) {
            val action = Native.playoutPacket(playout, timestamp, out.queuedUs(), pcm, length, out.channels, out.rate)
            if (action < 0) return
            if (action > 0) out.writeSilence(action)
            out.write(pcm, length)
        }

        private fun runPcm() {
            val out = makeTrack(sampleRate, channels)
            while (!closed.get()) {
                // Closing interrupts the wait.
                val packet = queue.take()
                if (!Native.playoutAdmit(playout, packet.timestamp)) continue
                play(out, packet.data, packet.data.size, packet.timestamp)
            }
        }

        private fun runDecoder() {
            val format = MediaFormat.createAudioFormat(mime, sampleRate, channels)
            csd.forEachIndexed { i, bytes -> format.setByteBuffer("csd-$i", ByteBuffer.wrap(bytes)) }
            if (mime == MediaFormat.MIMETYPE_AUDIO_AAC) format.setInteger(MediaFormat.KEY_IS_ADTS, 0)
            val codec = MediaCodec.createDecoderByType(mime)
            val info = MediaCodec.BufferInfo()
            var out: Output? = null
            var pcm = ByteArray(0)
            // The RTP timestamp rides through the decoder as the presentation time.
            val timestamps = PlayoutFrames.Timestamps()
            val inFlight = InFlight()
            try {
                // In here, so a decoder that refuses the format is released too.
                codec.configure(format, null, null, 0)
                codec.start()
                while (!closed.get()) {
                    // Output still to come is taken every 20 ms; with none, the thread sleeps
                    // until the next packet (closing interrupts the wait).
                    val packet = if (inFlight.pending(SystemClock.elapsedRealtime())) {
                        queue.poll(20, TimeUnit.MILLISECONDS)
                    } else {
                        queue.take()
                    }
                    var wait = 0L
                    if (packet != null && Native.playoutAdmit(playout, packet.timestamp)) {
                        val index = codec.dequeueInputBuffer(10_000)
                        if (index >= 0) {
                            val pts = timestamps.extend(packet.timestamp)
                            val buffer = codec.getInputBuffer(index)!!
                            buffer.clear()
                            val size = minOf(packet.data.size, buffer.capacity())
                            buffer.put(packet.data, 0, size)
                            codec.queueInputBuffer(index, 0, size, pts, 0)
                            inFlight.queued(pts, SystemClock.elapsedRealtime())
                            // Take its output now rather than with the next packet, so the
                            // playout sees it when it arrived.
                            wait = OUTPUT_WAIT_US
                        }
                    }
                    while (true) {
                        val index = codec.dequeueOutputBuffer(info, wait)
                        wait = 0
                        if (index == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                            val f = codec.outputFormat
                            out?.track?.release()
                            out = makeTrack(
                                f.getInteger(MediaFormat.KEY_SAMPLE_RATE),
                                f.getInteger(MediaFormat.KEY_CHANNEL_COUNT),
                            )
                            continue
                        }
                        if (index < 0) break
                        inFlight.released(info.presentationTimeUs)
                        val buffer = codec.getOutputBuffer(index)
                        if (buffer != null && info.size > 0) {
                            val o = out ?: makeTrack(sampleRate, channels).also { out = it }
                            if (pcm.size < info.size) pcm = ByteArray(info.size)
                            buffer.position(info.offset)
                            buffer.get(pcm, 0, info.size)
                            play(o, pcm, info.size, info.presentationTimeUs.toInt())
                        }
                        codec.releaseOutputBuffer(index, false)
                    }
                }
            } finally {
                runCatching { codec.stop() }
                codec.release()
            }
        }
    }

    /** Bytes of silence written at a time. */
    private const val SILENCE_CHUNK = 4096

    /** How long to wait for a packet's decoded output before going on, in microseconds. */
    private const val OUTPUT_WAIT_US = 5_000L
}

/** Frame and timestamp arithmetic for the playout, apart so JVM tests cover it. */
object PlayoutFrames {
    /** Frames that play in [us] microseconds at [rate]. */
    fun frames(us: Long, rate: Int): Long = us * rate / 1_000_000

    /**
     * Audio written to a track and not yet played, in microseconds: [written] frames less the
     * playback head, which `AudioTrack` reports as an unsigned 32-bit count in an `Int` that
     * wraps (after about 24.8 hours on one track at 48 kHz). What is queued is far less than
     * 2^31 frames, so the difference of the two counts' low 32 bits, as a signed `Int`, is it.
     */
    fun queuedUs(written: Long, head: Int, rate: Int): Long =
        (written.toInt() - head).toLong().coerceAtLeast(0) * 1_000_000 / rate

    /**
     * An `AudioTrack` buffer in frames that holds the largest cushion, the playout's margin
     * above it (its hard cap: a third more, at least two packets; 100 ms here) and room for a
     * packet being written, and at least twice Android's minimum ([minFrames]).
     */
    fun bufferFrames(rate: Int, cushionMaxMs: Int, minFrames: Int): Int {
        val ms = cushionMaxMs + maxOf(cushionMaxMs / 3, 100) + 100
        return maxOf(minFrames * 2, frames(ms * 1000L, rate).toInt())
    }

    /** RTP timestamps extended past their 32-bit wrap, so they keep increasing (decoder presentation times). */
    class Timestamps {
        private var epoch = 0L
        private var previous: Long? = null

        fun extend(timestamp: Int): Long {
            val ticks = timestamp.toLong() and 0xFFFF_FFFFL
            previous?.let { if (ticks < it - (1L shl 31)) epoch += 1L shl 32 }
            previous = ticks
            return epoch + ticks
        }
    }
}

/**
 * The microphone for calls and Siri: 16-bit PCM at the stream's rate, in 20 ms chunks, to
 * Rust. Needs the RECORD_AUDIO permission. Without a microphone (turned off, not permitted,
 * none on a TV, or one that does not open) the phone gets silence in the same format and at
 * the same pace: it expects the uplink on every stream that asks for one.
 */
object Microphone {
    private const val TAG = "carplay-mic"
    private val captures = ConcurrentHashMap<Long, Thread>()

    /**
     * Captures for a stream in 20 ms packets (`framesPerPacket` frames) and passes each to
     * Rust: PCM as it is, or Opus-encoded at `bitrate` when `codec` is `opus`.
     */
    @SuppressLint("MissingPermission")
    fun open(
        stream: Long,
        codec: String,
        sampleRate: Int,
        channels: Int,
        framesPerPacket: Int,
        bitrate: Int,
        audioType: String,
        allowed: Boolean,
    ) {
        close(stream)
        val thread = Thread({
            val encoder = if (codec == "opus") {
                try {
                    OpusEncoder(sampleRate, bitrate).also {
                        Log.i(TAG, "stream $stream: Opus ${sampleRate / 1000} kHz at ${bitrate / 1000} kbit/s with ${it.name}")
                    }
                } catch (e: Exception) {
                    val message = "cannot encode the microphone as Opus (${e.message}); the iPhone will not hear it"
                    Log.e(TAG, message)
                    AppState.log("E microphone: $message")
                    return@Thread
                }
            } else {
                null
            }
            val chunk = framesPerPacket * channels * 2
            var record = if (allowed) record(sampleRate, channels, chunk, audioType) else null
            if (record == null) {
                val why = if (allowed) "the microphone did not open" else "no microphone (off in Settings or not permitted)"
                Log.i(TAG, "stream $stream: $why; the phone gets silence")
                AppState.log("I microphone: $why; the iPhone gets silence")
            }
            val buffer = ByteArray(chunk)
            // Silence goes out at the pace a microphone would deliver it.
            val packetNanos = framesPerPacket * 1_000_000_000L / sampleRate
            var next = System.nanoTime()
            try {
                record?.startRecording()
                while (!Thread.currentThread().isInterrupted) {
                    var filled = 0
                    val capture = record
                    if (capture != null) {
                        var error = 0
                        while (filled < chunk) {
                            val n = capture.read(buffer, filled, chunk - filled)
                            if (n <= 0) {
                                error = n
                                break
                            }
                            filled += n
                        }
                        if (filled <= 0) {
                            // It opened, but reading from it fails (an error code, or nothing):
                            // silence from now on, as without one.
                            Log.w(TAG, "stream $stream: microphone read failed ($error); the phone gets silence")
                            AppState.log("E microphone: it stopped recording ($error); the iPhone gets silence")
                            runCatching { capture.stop() }
                            capture.release()
                            record = null
                            next = System.nanoTime()
                            continue
                        }
                    } else {
                        next += packetNanos
                        val wait = next - System.nanoTime()
                        if (wait > 0) Thread.sleep(wait / 1_000_000, (wait % 1_000_000).toInt())
                        filled = chunk
                    }
                    if (encoder == null) {
                        Native.microphone(stream, buffer, filled)
                    } else {
                        // One RTP packet per Opus packet; Rust counts each as framesPerPacket.
                        for (packet in encoder.encode(buffer, filled)) Native.microphone(stream, packet, packet.size)
                    }
                }
            } catch (_: InterruptedException) {
                // Closed.
            } catch (e: Exception) {
                // The capture or the encoder failed (a codec error, or the media server went
                // away); uncaught, it would end the app.
                Log.w(TAG, "stream $stream: microphone failed", e)
                AppState.log("E microphone: ${e.message ?: e}; the iPhone no longer hears it")
            } finally {
                record?.let {
                    runCatching { it.stop() }
                    it.release()
                }
                encoder?.close()
            }
        }, "carplay-mic-$stream")
        captures[stream] = thread
        thread.start()
    }

    fun close(stream: Long) {
        captures.remove(stream)?.interrupt()
    }

    /** An initialized capture at the stream's rate, or null when there is no usable microphone. */
    @SuppressLint("MissingPermission")
    private fun record(sampleRate: Int, channels: Int, chunk: Int, audioType: String): AudioRecord? {
        val mask = if (channels == 1) AudioFormat.CHANNEL_IN_MONO else AudioFormat.CHANNEL_IN_STEREO
        val min = AudioRecord.getMinBufferSize(sampleRate, mask, AudioFormat.ENCODING_PCM_16BIT)
        val source = if (audioType == "telephony") {
            MediaRecorder.AudioSource.VOICE_COMMUNICATION
        } else {
            MediaRecorder.AudioSource.VOICE_RECOGNITION
        }
        val record = try {
            AudioRecord(source, sampleRate, mask, AudioFormat.ENCODING_PCM_16BIT, maxOf(min, chunk * 4))
        } catch (e: Exception) {
            Log.w(TAG, "cannot open the microphone", e)
            return null
        }
        if (record.state != AudioRecord.STATE_INITIALIZED) {
            Log.w(TAG, "microphone did not initialize at $sampleRate Hz")
            record.release()
            return null
        }
        return record
    }

    fun closeAll() {
        captures.keys.toList().forEach { close(it) }
    }
}
