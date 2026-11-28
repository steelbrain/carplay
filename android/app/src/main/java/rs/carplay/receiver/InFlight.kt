package rs.carplay.receiver

/**
 * Input given to a `MediaCodec` decoder that has not come out of it yet, so the decoder's
 * thread polls for output only while some may still come, and otherwise sleeps until the next
 * input. Input is known by its presentation time: decoders put pictures and packets out in
 * presentation order, so output at a time accounts for every input up to it, including input
 * the decoder dropped (frames before a key frame). A decoder may also keep input back until
 * more arrives: [holdMs] after the last input, what is left comes out only with more input,
 * which wakes the thread anyway. Times are milliseconds on a monotonic clock. One decoder
 * thread uses it.
 */
class InFlight(private val holdMs: Long = HOLD_MS) {
    /** Presentation times of the input still inside, in the order queued. */
    private val times = LongArray(MAX_INSIDE)
    private var count = 0
    private var lastQueued = 0L

    /** Input with this presentation time was queued. */
    fun queued(presentationTime: Long, now: Long) {
        if (count == times.size) {
            // More than any decoder holds: the oldest is long gone.
            System.arraycopy(times, 1, times, 0, count - 1)
            count--
        }
        times[count++] = presentationTime
        lastQueued = now
    }

    /** Output with this presentation time came out. */
    fun released(presentationTime: Long) {
        var kept = 0
        for (i in 0 until count) {
            if (times[i] > presentationTime) times[kept++] = times[i]
        }
        count = kept
    }

    /** The decoder started over or went away. */
    fun reset() {
        count = 0
    }

    /** Whether output may still come out without more input. */
    fun pending(now: Long): Boolean = count > 0 && now - lastQueued < holdMs

    companion object {
        const val HOLD_MS = 1_000L

        /** Input remembered at most; decoders have far fewer buffers. */
        const val MAX_INSIDE = 64
    }
}
