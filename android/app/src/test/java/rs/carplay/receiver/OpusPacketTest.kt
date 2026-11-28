package rs.carplay.receiver

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/** [OpusEncoder.packetDurationUs]: an Opus packet's length from its TOC byte (RFC 6716 §3.1, §3.2). */
class OpusPacketTest {
    private fun packet(vararg bytes: Int) = ByteArray(bytes.size) { bytes[it].toByte() }

    @Test
    fun durationsFollowTheConfigurationAndFrameCount() {
        // Config 27 (CELT fullband, 20 ms), one frame (code 0): what the encoder puts out.
        assertEquals(20_000, OpusEncoder.packetDurationUs(packet(27 shl 3)))
        // Two frames (codes 1 and 2).
        assertEquals(40_000, OpusEncoder.packetDurationUs(packet((27 shl 3) or 1)))
        assertEquals(40_000, OpusEncoder.packetDurationUs(packet((27 shl 3) or 2)))
        // Code 3: the frame count in the next byte's low six bits; config 1 (SILK, 20 ms).
        assertEquals(60_000, OpusEncoder.packetDurationUs(packet((1 shl 3) or 3, 3)))
    }

    @Test
    fun malformedPacketsHaveNoDuration() {
        assertNull(OpusEncoder.packetDurationUs(ByteArray(0)))
        // Code 3 without its frame-count byte, or with a count of zero (§3.2.5: M must not be 0).
        assertNull(OpusEncoder.packetDurationUs(packet((27 shl 3) or 3)))
        assertNull(OpusEncoder.packetDurationUs(packet((27 shl 3) or 3, 0)))
        assertNull(OpusEncoder.packetDurationUs(packet((27 shl 3) or 3, 0x80)))
    }
}
