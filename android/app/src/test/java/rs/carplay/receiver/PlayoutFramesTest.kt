package rs.carplay.receiver

import org.junit.Assert.assertEquals
import org.junit.Test

class PlayoutFramesTest {
    @Test
    fun framesAndQueue() {
        assertEquals(960L, PlayoutFrames.frames(20_000, 48_000))
        assertEquals(5_760L, PlayoutFrames.frames(120_000, 48_000))
        assertEquals(20_000L, PlayoutFrames.queuedUs(written = 960, head = 0, rate = 48_000))
        // Played past what was written (a reading taken mid-write): nothing queued, not negative.
        assertEquals(0L, PlayoutFrames.queuedUs(written = 960, head = 1_000, rate = 48_000))
        // The head is unsigned: past 2^31 frames (about 12 hours at 48 kHz) the Int is negative.
        val written = 3_000_000_000L
        assertEquals(20_000L, PlayoutFrames.queuedUs(written, (written - 960).toInt(), 48_000))
    }

    @Test
    fun theQueueStaysRightWhenThePlaybackHeadWraps() {
        // The head is a 32-bit count: at 48 kHz it wraps after about 24.8 hours on one track,
        // while the frames written go on counting.
        val wrap = 1L shl 32
        // Written past the wrap, the head not yet.
        assertEquals(20_000L, PlayoutFrames.queuedUs(wrap + 500, (wrap - 460).toInt(), 48_000))
        // Both past it: the head starts again from 0.
        assertEquals(20_000L, PlayoutFrames.queuedUs(wrap + 1_060, 100, 48_000))
        assertEquals(20_000L, PlayoutFrames.queuedUs(2 * wrap + 960, 0, 48_000))
        // Played past what was written, across the wrap: still nothing queued.
        assertEquals(0L, PlayoutFrames.queuedUs(wrap - 20, 20, 48_000))
    }

    @Test
    fun bufferHoldsTheLargestCushionAndItsMargin() {
        // A 750 ms cushion: 750 ms + 250 ms (a third) + 100 ms.
        assertEquals(52_800, PlayoutFrames.bufferFrames(48_000, 750, minFrames = 1_000))
        // Calls: 80 ms + 100 ms + 100 ms.
        assertEquals(13_440, PlayoutFrames.bufferFrames(48_000, 80, minFrames = 1_000))
        // Never under twice Android's minimum.
        assertEquals(40_000, PlayoutFrames.bufferFrames(48_000, 80, minFrames = 20_000))
    }

    @Test
    fun timestampsKeepIncreasingPastTheWrap() {
        val t = PlayoutFrames.Timestamps()
        assertEquals(0xFFFF_FC40L, t.extend(0xFFFF_FC40L.toInt()))
        assertEquals(1L shl 32, t.extend(0))
        assertEquals((1L shl 32) + 960, t.extend(960))
        // The decoder hands the presentation time back; its low 32 bits are the timestamp.
        assertEquals(960, t.extend(960).toInt())
    }
}
