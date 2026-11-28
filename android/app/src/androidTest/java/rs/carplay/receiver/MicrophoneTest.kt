package rs.carplay.receiver

import android.Manifest
import android.annotation.SuppressLint
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import android.util.Log
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import kotlin.math.PI
import kotlin.math.sin

/**
 * The microphone formats the iPhone picks over Wi-Fi: Opus mono at 16, 24 (Siri) and 48 kHz
 * (calls), 20 ms per packet, at the bit rates Rust asks for (`audio.rs`).
 */
@RunWith(AndroidJUnit4::class)
class MicrophoneTest {
    @Test
    fun opus16kHz() = encode(16_000, 32_000)

    @Test
    fun opus24kHz() = encode(24_000, 32_000)

    @Test
    fun opus48kHz() = encode(48_000, 64_000)

    @Test
    fun recordOpensAtTheOpusRates() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        instrumentation.uiAutomation.grantRuntimePermission(instrumentation.targetContext.packageName, Manifest.permission.RECORD_AUDIO)
        for (rate in intArrayOf(16_000, 24_000, 48_000)) {
            for (source in intArrayOf(MediaRecorder.AudioSource.VOICE_COMMUNICATION, MediaRecorder.AudioSource.VOICE_RECOGNITION)) {
                val state = record(rate, source)
                Log.i(TAG, "AudioRecord at $rate Hz, source $source: state $state")
                assertEquals("AudioRecord at $rate Hz, source $source", AudioRecord.STATE_INITIALIZED, state)
            }
        }
    }

    @SuppressLint("MissingPermission")
    private fun record(rate: Int, source: Int): Int {
        val min = AudioRecord.getMinBufferSize(rate, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
        val record = AudioRecord(source, rate, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT, maxOf(min, rate / 50 * 2 * 4))
        return record.state.also { record.release() }
    }

    /** Two seconds of a 440 Hz tone in 20 ms pieces, paced as the capture thread feeds it. */
    private fun encode(rate: Int, bitrate: Int) {
        val frames = rate / OpusEncoder.PACKETS_PER_SECOND
        val pcm = ByteArray(frames * 2)
        val packets = mutableListOf<ByteArray>()
        var phase = 0.0
        OpusEncoder(rate, bitrate).use { encoder ->
            repeat(PIECES) {
                for (i in 0 until frames) {
                    val sample = (sin(phase) * 8000).toInt()
                    phase += 2 * PI * 440 / rate
                    pcm[2 * i] = sample.toByte()
                    pcm[2 * i + 1] = (sample shr 8).toByte()
                }
                packets += encoder.encode(pcm, pcm.size)
                Thread.sleep(1000L / OpusEncoder.PACKETS_PER_SECOND)
            }
            val sizes = packets.map { it.size }
            Log.i(
                TAG,
                "$rate Hz with ${encoder.name}: ${packets.size} packets from $PIECES pieces, " +
                    "${sizes.minOrNull()}-${sizes.maxOrNull()} bytes, average ${sizes.average().toInt()}, " +
                    "TOC ${packets.map { it[0].toInt() and 0xFF }.distinct().joinToString { "0x%02X".format(it) }}",
            )
            assertEquals("input dropped", 0, encoder.dropped)
        }
        // The encoder may still hold the last piece or two when the input stops.
        assertTrue("${packets.size} packets for $PIECES pieces", packets.size in PIECES - 3..PIECES)
        for (packet in packets) {
            assertFalse("codec config passed on", String(packet.copyOf(minOf(8, packet.size))) == "OpusHead")
            assertEquals("packet duration", 20_000, OpusEncoder.packetDurationUs(packet))
        }
        // About the requested bit rate: bytes per 20 ms = bitrate / 8 / 50.
        val average = packets.drop(5).map { it.size }.average()
        val expected = bitrate / 8.0 / OpusEncoder.PACKETS_PER_SECOND
        assertTrue("average $average bytes, expected about $expected", average in expected * 0.5..expected * 1.5)
    }

    companion object {
        private const val TAG = "carplay-mic-test"
        private const val PIECES = 100
    }
}
