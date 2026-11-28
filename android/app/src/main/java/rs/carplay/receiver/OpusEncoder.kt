package rs.carplay.receiver

import android.media.MediaCodec
import android.media.MediaCodecList
import android.media.MediaFormat
import java.io.Closeable
import java.io.IOException

/**
 * Mono Opus for the microphone, with `MediaCodec`'s Opus encoder (Android 10 and later). Feed
 * it 20 ms of 16-bit little-endian PCM at a time; each call returns the Opus packets that came
 * out, one per 20 ms, without the codec-config buffers (the phone needs only the packets).
 *
 * Over Wi-Fi the iPhone picks Opus for calls (48 kHz) and Siri (24 kHz) and uses the same
 * format for the microphone, so a PCM microphone is not heard there.
 */
class OpusEncoder(val sampleRate: Int, bitrate: Int) : Closeable {
    private val codec: MediaCodec
    private val info = MediaCodec.BufferInfo()
    private var ptsUs = 0L

    /** The encoder's name, e.g. `c2.android.opus.encoder`. */
    val name: String

    /** Input that found no free encoder buffer and was dropped. */
    var dropped = 0
        private set

    init {
        val format = MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_OPUS, sampleRate, 1).apply {
            setInteger(MediaFormat.KEY_BIT_RATE, bitrate)
            setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, sampleRate / PACKETS_PER_SECOND * 2 * 4)
        }
        name = MediaCodecList(MediaCodecList.REGULAR_CODECS).findEncoderForFormat(format)
            ?: throw IOException("this device has no Opus encoder for $sampleRate Hz mono")
        codec = MediaCodec.createByCodecName(name)
        try {
            codec.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            codec.start()
        } catch (e: Exception) {
            codec.release()
            throw IOException("the Opus encoder $name did not start at $sampleRate Hz: ${e.message}", e)
        }
    }

    /** Encodes the first `length` bytes of `pcm` (normally 20 ms) and returns what came out. */
    fun encode(pcm: ByteArray, length: Int): List<ByteArray> {
        val index = codec.dequeueInputBuffer(INPUT_WAIT_US)
        if (index >= 0) {
            val buffer = codec.getInputBuffer(index)
            if (buffer == null) {
                codec.queueInputBuffer(index, 0, 0, ptsUs, 0)
            } else {
                buffer.clear()
                val n = minOf(length, buffer.remaining())
                buffer.put(pcm, 0, n)
                codec.queueInputBuffer(index, 0, n, ptsUs, 0)
                ptsUs += n / 2 * 1_000_000L / sampleRate
            }
        } else {
            dropped++
        }
        return drain()
    }

    private fun drain(): List<ByteArray> {
        val packets = mutableListOf<ByteArray>()
        while (true) {
            val index = codec.dequeueOutputBuffer(info, 0)
            if (index == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) continue
            if (index < 0) break
            val config = info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0
            if (!config && info.size > 0) {
                codec.getOutputBuffer(index)?.let { buffer ->
                    buffer.position(info.offset)
                    buffer.limit(info.offset + info.size)
                    packets += ByteArray(info.size).also { buffer.get(it) }
                }
            }
            codec.releaseOutputBuffer(index, false)
        }
        return packets
    }

    override fun close() {
        runCatching { codec.stop() }
        codec.release()
    }

    companion object {
        /** 20 ms packets. */
        const val PACKETS_PER_SECOND = 50

        /** Up to one packet's time for a free input buffer; capture buffers several packets. */
        private const val INPUT_WAIT_US = 20_000L

        /**
         * The audio an Opus packet holds, in microseconds, from its TOC byte (RFC 6716 §3.1),
         * or null if the packet is malformed.
         */
        fun packetDurationUs(packet: ByteArray): Int? {
            if (packet.isEmpty()) return null
            val toc = packet[0].toInt() and 0xFF
            val config = toc shr 3
            val frameUs = when {
                config < 12 -> intArrayOf(10_000, 20_000, 40_000, 60_000)[config % 4]
                config < 16 -> intArrayOf(10_000, 20_000)[config % 2]
                else -> intArrayOf(2_500, 5_000, 10_000, 20_000)[config % 4]
            }
            val frames = when (toc and 3) {
                0 -> 1
                1, 2 -> 2
                // Code 3: the frame count M in the next byte, which must not be zero (§3.2.5).
                else -> if (packet.size > 1) (packet[1].toInt() and 0x3F).takeIf { it > 0 } ?: return null else return null
            }
            return frameUs * frames
        }
    }
}
