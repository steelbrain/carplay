package rs.carplay.receiver

import android.view.MotionEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/** [FirstFinger]: the home screen follows the finger that starts a gesture, and only it. */
class HomeTouchTest {
    /** An event's pointers, by ID in index order, as `MotionEvent` lists them. */
    private fun FirstFinger.on(action: Int, ids: List<Int>, actionIndex: Int = 0) =
        next(action, actionIndex, { ids[it] }, { ids.indexOf(it) })

    @Test
    fun oneFingerGoesThroughAsItIs() {
        val finger = FirstFinger()
        assertEquals(0 to 0, finger.on(MotionEvent.ACTION_DOWN, listOf(0)))
        assertEquals(2 to 0, finger.on(MotionEvent.ACTION_MOVE, listOf(0)))
        assertEquals(1 to 0, finger.on(MotionEvent.ACTION_UP, listOf(0)))
        // The next gesture starts over.
        assertEquals(0 to 0, finger.on(MotionEvent.ACTION_DOWN, listOf(0)))
        assertEquals(3 to 0, finger.on(MotionEvent.ACTION_CANCEL, listOf(0)))
    }

    @Test
    fun theFirstFingerLiftingEndsTheTouchEvenWithAnotherDown() {
        val finger = FirstFinger()
        assertEquals(0 to 0, finger.on(MotionEvent.ACTION_DOWN, listOf(0)))
        // A second finger: ignored, the first one still moves.
        assertNull(finger.on(MotionEvent.ACTION_POINTER_DOWN, listOf(0, 1), actionIndex = 1))
        assertEquals(2 to 0, finger.on(MotionEvent.ACTION_MOVE, listOf(0, 1)))
        // The first lifts: Rust gets its release where it lifted.
        assertEquals(1 to 0, finger.on(MotionEvent.ACTION_POINTER_UP, listOf(0, 1), actionIndex = 0))
        // The second, now at index 0, is not taken for the first moving or lifting.
        assertNull(finger.on(MotionEvent.ACTION_MOVE, listOf(1)))
        assertNull(finger.on(MotionEvent.ACTION_UP, listOf(1)))
    }

    @Test
    fun theOtherFingerLiftingFirstChangesNothing() {
        val finger = FirstFinger()
        finger.on(MotionEvent.ACTION_DOWN, listOf(0))
        finger.on(MotionEvent.ACTION_POINTER_DOWN, listOf(0, 1), actionIndex = 1)
        assertNull(finger.on(MotionEvent.ACTION_POINTER_UP, listOf(0, 1), actionIndex = 1))
        assertEquals(2 to 0, finger.on(MotionEvent.ACTION_MOVE, listOf(0)))
        assertEquals(1 to 0, finger.on(MotionEvent.ACTION_UP, listOf(0)))
        // A finger that went down second keeps its index after the first's: read where it is.
        finger.on(MotionEvent.ACTION_DOWN, listOf(4))
        finger.on(MotionEvent.ACTION_POINTER_DOWN, listOf(2, 4), actionIndex = 0)
        assertEquals(2 to 1, finger.on(MotionEvent.ACTION_MOVE, listOf(2, 4)))
    }
}
