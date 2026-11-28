package rs.carplay.receiver

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * What closing the app, coming back to it, starting at boot or after an update, and calling
 * paired phones do: [Closing], [BootReceiver.decide], [CarPlayActivity.belongsInFront],
 * [DialGuard], and for the decoders [KeyFrameRequests] and [InFlight].
 */
class LifecycleTest {
    private val main = "rs.carplay.receiver.MainActivity"
    private val carPlay = "rs.carplay.receiver.CarPlayActivity"

    @Test
    fun onlyRemovingTheLastTaskClosesTheApp() {
        // Android may still list the removed task while it calls onTaskRemoved.
        assertTrue(Closing.lastTask(main, listOf(main)))
        assertTrue(Closing.lastTask(main, emptyList()))
        assertTrue(Closing.lastTask(carPlay, listOf(carPlay, null)))
        // CarPlay's own task is left (or the home screen's): the receiver keeps running.
        assertFalse(Closing.lastTask(main, listOf(carPlay)))
        assertFalse(Closing.lastTask(carPlay, listOf(main, carPlay)))
        // Without a root intent, any task left keeps it running.
        assertFalse(Closing.lastTask(null, listOf(main)))
        assertTrue(Closing.lastTask(null, emptyList()))
    }

    @Test
    fun aBootStartsTheReceiverOnAHeadUnitUnlessTheUserClosedTheApp() {
        fun decide(opened: Boolean = true, startOnBoot: Boolean = true, closed: Boolean = false, wasRunning: Boolean = false, run: Run = Run.STOPPED) =
            BootReceiver.decide(boot = true, opened, startOnBoot, closed, wasRunning, run)
        // Whether it ran before the power went off or not.
        assertEquals(BootReceiver.Decision.START, decide())
        assertEquals(BootReceiver.Decision.START, decide(wasRunning = true))
        // Quit, the last card removed from Recents, or Stop in the notification: it stays stopped.
        assertEquals(BootReceiver.Decision.CLOSED, decide(closed = true))
        // Never opened, or a TV (turned on to watch something else), even if it ran before: nothing to start.
        assertEquals(BootReceiver.Decision.NONE, decide(opened = false))
        assertEquals(BootReceiver.Decision.NONE, decide(startOnBoot = false))
        assertEquals(BootReceiver.Decision.NONE, decide(startOnBoot = false, wasRunning = true))
        assertEquals(BootReceiver.Decision.NONE, decide(opened = false, closed = true))
        // Already started (the app was opened first): left as it is.
        for (run in listOf(Run.STARTING, Run.RUNNING, Run.STOPPING)) assertEquals(BootReceiver.Decision.NONE, decide(run = run))
    }

    @Test
    fun anUpdateStartsTheReceiverAgainIfItRanOnHeadUnitsAndTvsAlike() {
        fun decide(startOnBoot: Boolean = true, closed: Boolean = false, wasRunning: Boolean = true, run: Run = Run.STOPPED) =
            BootReceiver.decide(boot = false, opened = true, startOnBoot, closed, wasRunning, run)
        // The update ended the receiver the user left running: on a head unit and on a TV.
        assertEquals(BootReceiver.Decision.START, decide())
        assertEquals(BootReceiver.Decision.START, decide(startOnBoot = false))
        // It was not running (stopped by itself, or a TV that booted since): it stays so.
        assertEquals(BootReceiver.Decision.NONE, decide(wasRunning = false))
        assertEquals(BootReceiver.Decision.NONE, decide(startOnBoot = false, wasRunning = false))
        // The user closed the app.
        assertEquals(BootReceiver.Decision.CLOSED, decide(closed = true))
        assertEquals(BootReceiver.Decision.CLOSED, decide(startOnBoot = false, closed = true))
        assertEquals(BootReceiver.Decision.NONE, BootReceiver.decide(boot = false, false, true, false, true, Run.STOPPED))
        // Started meanwhile (Android started its service again first): left as it is.
        assertEquals(BootReceiver.Decision.NONE, decide(run = Run.RUNNING))
        // Updated from a version that kept no record: as it did, a head unit starts, a TV not.
        assertTrue(Revival.ranBeforeUpdate(recorded = null, startOnBoot = true))
        assertFalse(Revival.ranBeforeUpdate(recorded = null, startOnBoot = false))
        assertFalse(Revival.ranBeforeUpdate(recorded = false, startOnBoot = true))
        assertTrue(Revival.ranBeforeUpdate(recorded = true, startOnBoot = false))
    }

    @Test
    fun aReceiverWhoseProcessEndedComesBackUnlessClosedRevokedOrEndingAgainAndAgain() {
        val now = 50 * 60_000L
        fun decide(closed: Boolean = false, running: Boolean = true, run: Run = Run.STOPPED, revoked: List<String> = emptyList(), restarts: List<Long> = emptyList()) =
            Revival.decide(closed, running, run, revoked, restarts, now)
        assertEquals(Revival.Decision.START, decide())
        // The user closed the app (also while it was stopping, before the process ended).
        assertEquals(Revival.Decision.CLOSED, decide(closed = true))
        assertEquals(Revival.Decision.CLOSED, decide(closed = true, running = false))
        // It had stopped (the service was started only to stop), or it runs already.
        assertEquals(Revival.Decision.NONE, decide(running = false))
        assertEquals(Revival.Decision.NONE, decide(run = Run.STARTING))
        // Android ends the app's process when a permission is revoked: it stays stopped.
        assertEquals(Revival.Decision.REVOKED, decide(revoked = listOf("android.permission.BLUETOOTH_CONNECT")))
        // Ended twice within the window: a third start. A third time: no more.
        val minute = 60_000L
        assertEquals(Revival.Decision.START, decide(restarts = listOf(now - 9 * minute, now - minute)))
        assertEquals(Revival.Decision.TOO_MANY, decide(restarts = listOf(now - 9 * minute, now - 5 * minute, now - minute)))
        // Starts older than the window, or from before a reboot (later than now), do not count.
        assertEquals(Revival.Decision.START, decide(restarts = listOf(now - 11 * minute, now - 10 * minute, now - minute)))
        assertEquals(Revival.Decision.START, decide(restarts = listOf(now + minute, now + 2 * minute, now - minute)))
        assertEquals(listOf(now - minute, now), Revival.recent(listOf(now - 20 * minute, now - minute, now, now + 1), now))
    }

    @Test
    fun restartTimesSurviveBeingStored() {
        val times = listOf(1L, 600_000L, 123_456_789_012L)
        assertEquals(times, Revival.parse(Revival.format(times)))
        assertEquals(emptyList<Long>(), Revival.parse(null))
        assertEquals(emptyList<Long>(), Revival.parse(""))
        // Not written by the app: what is not a time is skipped.
        assertEquals(listOf(5L, 7L), Revival.parse("5,x,,7, "))
    }

    @Test
    fun carPlayComesBackOnlyWhileThePhoneHasTheScreen() {
        val showing = ReceiverStatus(run = Run.RUNNING, phase = "connected", video = true)
        assertTrue(CarPlayActivity.belongsInFront(showing))
        // The user gave the screen to Android (the dock's icon, or Back held): the home stays.
        assertFalse(CarPlayActivity.belongsInFront(showing.copy(hostScreen = true)))
        // No picture yet, or none any more: the home screen says what is happening.
        assertFalse(CarPlayActivity.belongsInFront(showing.copy(video = false)))
        assertFalse(CarPlayActivity.belongsInFront(showing.copy(phase = "waiting")))
        assertFalse(CarPlayActivity.belongsInFront(showing.copy(run = Run.STOPPING)))
    }

    @Test
    fun aPictureStartingBringsCarPlayUpOnlyWhileThePhoneHasTheScreen() {
        val showing = ReceiverStatus(run = Run.RUNNING, phase = "connected", video = true)
        assertTrue(CarPlayActivity.showsWhenPictureStarts(wasVideo = false, status = showing))
        // Already running: nothing new to show.
        assertFalse(CarPlayActivity.showsWhenPictureStarts(wasVideo = true, status = showing))
        // The screen is Android's: the phone setting its picture up again (or the home screen
        // seeing the change late, when it comes back) does not take it back from the user.
        assertFalse(CarPlayActivity.showsWhenPictureStarts(wasVideo = false, status = showing.copy(hostScreen = true)))
    }

    private class MemoryStore : DialGuard.Store {
        override var addresses: Set<String> = emptySet()
    }

    @Test
    fun aCallThatMakesAndroidAskToPairIsNotRepeated() {
        val store = MemoryStore()
        val guard = DialGuard(store)
        val phone = "aa:bb:cc:dd:ee:01"
        assertTrue(guard.allowed(phone))
        guard.dialStarted(phone)
        assertTrue(guard.pairingRequested("AA:BB:CC:DD:EE:01", now = 1_000))
        guard.dialEnded(phone, now = 2_000)
        assertFalse(guard.allowed(phone))
        assertEquals(setOf("AA:BB:CC:DD:EE:01"), store.addresses)
        // Kept: a new guard over the same store (the next start) does not call it either.
        assertFalse(DialGuard(store).allowed(phone))
        // It paired again: it may be called.
        assertTrue(guard.clear(phone))
        assertTrue(guard.allowed(phone))
        assertFalse(guard.clear(phone))
    }

    @Test
    fun aPairingRequestTheReceiverDidNotCauseChangesNothing() {
        val store = MemoryStore()
        val guard = DialGuard(store, graceMs = 5_000)
        // A new iPhone pairing from its own side, while nothing is being called.
        assertFalse(guard.pairingRequested("AA:BB:CC:DD:EE:09", now = 0))
        // Another phone was called; the request is for a different one.
        guard.dialStarted("AA:BB:CC:DD:EE:01")
        assertFalse(guard.pairingRequested("AA:BB:CC:DD:EE:02", now = 10))
        guard.dialEnded("AA:BB:CC:DD:EE:01", now = 1_000)
        // Shortly after the call ended it still counts; later it does not.
        assertTrue(guard.pairingRequested("AA:BB:CC:DD:EE:01", now = 6_000))
        guard.clear("AA:BB:CC:DD:EE:01")
        assertFalse(guard.pairingRequested("AA:BB:CC:DD:EE:01", now = 6_001))
        assertTrue(store.addresses.isEmpty())
    }

    @Test
    fun aCallRightAfterANewBondIsNotHeldAgainstThePhone() {
        val store = MemoryStore()
        val guard = DialGuard(store)
        // The iPhone bonded in the pairing window but gave up its side (it confirmed first and
        // Android's dialog waited); the receiver's call makes Android ask to pair it again. The
        // user is pairing: confirming the code mends it, and the phone stays callable.
        guard.dialStarted("AA:BB:CC:DD:EE:01")
        assertFalse(guard.pairingRequested("AA:BB:CC:DD:EE:01", now = 1_000, windowOpen = true))
        guard.dialEnded("AA:BB:CC:DD:EE:01", now = 2_000)
        assertTrue(guard.allowed("AA:BB:CC:DD:EE:01"))
        assertTrue(store.addresses.isEmpty())
    }

    @Test
    fun aRestartedDecoderAsksForAKeyFrameUntilOneArrives() {
        val requests = KeyFrameRequests(retryMs = 500)
        assertFalse(requests.waiting)
        assertFalse(requests.poll(0))
        requests.restarted(1_000)
        assertTrue(requests.waiting)
        assertFalse(requests.poll(1_200))
        assertTrue(requests.poll(1_500))
        assertFalse(requests.poll(1_700))
        assertTrue(requests.poll(2_000))
        assertEquals(1_100L to 3, requests.received(2_100))
        assertFalse(requests.waiting)
        assertNull(requests.received(2_200))
        assertFalse(requests.poll(5_000))
    }

    @Test
    fun theDecoderThreadWakesWhenTheNextKeyFrameRequestIsDue() {
        val requests = KeyFrameRequests(retryMs = 500)
        assertNull(requests.dueIn(0))
        requests.restarted(1_000)
        assertEquals(500L, requests.dueIn(1_000))
        assertEquals(200L, requests.dueIn(1_300))
        assertEquals(0L, requests.dueIn(1_600))
        assertTrue(requests.poll(1_600))
        assertEquals(500L, requests.dueIn(1_600))
        // Dropped frames ask too, which puts the next request off.
        assertTrue(requests.dropped(2_100))
        assertEquals(500L, requests.dueIn(2_100))
        // Once a key frame came, or after the last try, nothing is due.
        requests.received(2_200)
        assertNull(requests.dueIn(2_200))
        requests.restarted(3_000)
        (1..KeyFrameRequests.MAX_ASKS).forEach { requests.poll(3_000L + it * 500) }
        assertNull(requests.dueIn(10_000))
    }

    @Test
    fun aDecoderIsDrainedOnlyWhileOutputMayStillCome() {
        val inFlight = InFlight(holdMs = 1_000)
        assertFalse(inFlight.pending(0))
        // Two frames in (presentation times 33 and 66 ms), one out, then the other.
        inFlight.queued(33_000L, now = 100)
        inFlight.queued(66_000L, now = 116)
        assertTrue(inFlight.pending(120))
        inFlight.released(33_000L)
        assertTrue(inFlight.pending(125))
        inFlight.released(66_000L)
        assertFalse(inFlight.pending(130))
        // Frames the decoder drops (before a key frame) are accounted for by the next one out.
        for (i in 3..8) inFlight.queued(i * 33_000L, now = 200L + i)
        inFlight.released(8 * 33_000L)
        assertFalse(inFlight.pending(210))
        // A frame the decoder keeps until more input comes stops the draining a while after
        // the last input.
        inFlight.queued(300_000L, now = 1_000)
        assertTrue(inFlight.pending(1_999))
        assertFalse(inFlight.pending(2_000))
        inFlight.reset()
        assertFalse(inFlight.pending(1_001))
        // More input than any decoder holds: the oldest is forgotten, the rest still counts.
        for (i in 1..InFlight.MAX_INSIDE + 10) inFlight.queued(i.toLong(), now = 3_000)
        inFlight.released(InFlight.MAX_INSIDE + 9L)
        assertTrue(inFlight.pending(3_001))
        inFlight.released(InFlight.MAX_INSIDE + 10L)
        assertFalse(inFlight.pending(3_001))
    }

    @Test
    fun aRestartedDecoderGetsOnlyKeyFramesWhileItAsksForOne() {
        val requests = KeyFrameRequests(retryMs = 500)
        assertFalse(requests.skips(0))
        requests.restarted(1_000)
        assertTrue(requests.skips(1_000))
        // The last of the requests goes at 3.5 s; its answer may take until 4 s.
        assertTrue(requests.skips(3_999))
        // No key frame by then: a stream that refreshes without them gets through.
        assertFalse(requests.skips(4_000))
        // Once the key frame reached the decoder, everything goes.
        requests.restarted(10_000)
        requests.received(10_040)
        assertFalse(requests.skips(10_050))
        // No decoder: nothing to keep from it.
        requests.restarted(20_000)
        requests.idle()
        assertFalse(requests.skips(20_000))
    }

    @Test
    fun aDecoderStartedOverWithAKeyFrameInHandAsksOnlyIfItDoesNotGetIn() {
        val requests = KeyFrameRequests(retryMs = 500)
        requests.restarted(1_000, asked = false)
        assertTrue(requests.waiting)
        assertFalse(requests.poll(1_100))
        // Taken at once: no request went out.
        assertEquals(20L to 0, requests.received(1_020))
        // Not taken after all: asked for from retryMs on, as many times as after any start.
        requests.restarted(2_000, asked = false)
        assertEquals(500L, requests.dueIn(2_000))
        assertEquals(KeyFrameRequests.MAX_ASKS, (1..20).count { requests.poll(2_000L + it * 500) })
    }

    @Test
    fun onlyADecoderThatTookAFrameIsStartedOverForAKeyFrame() {
        val requests = KeyFrameRequests(retryMs = 500)
        requests.restarted(1_000)
        // A new decoder with no input buffer for its first frame, a key frame: starting it over
        // would not help, and each key frame would do it again.
        assertFalse(requests.startsOver)
        requests.fed()
        // It took frames, then kept every input buffer (the emulator's decoder): a key frame
        // starts it over.
        assertTrue(requests.startsOver)
        // The decoder started over with the key frame in hand: until it takes that one (or
        // another), the next key frame does not start it over again.
        requests.restarted(2_000, asked = false)
        assertFalse(requests.startsOver)
        requests.fed()
        assertTrue(requests.startsOver)
    }

    @Test
    fun keyFrameRequestsStopAfterAFewTries() {
        val requests = KeyFrameRequests(retryMs = 500)
        requests.restarted(0)
        val asked = (1..20).count { requests.poll(it * 500L) }
        assertEquals(KeyFrameRequests.MAX_ASKS - 1, asked)
        // The decoder went away: nothing to wait for.
        requests.restarted(20_000)
        requests.idle()
        assertFalse(requests.poll(30_000))
    }

    @Test
    fun droppedFramesAskAtMostTwiceASecond() {
        val requests = KeyFrameRequests(retryMs = 500)
        assertTrue(requests.dropped(0))
        assertFalse(requests.dropped(100))
        assertFalse(requests.dropped(499))
        assertTrue(requests.dropped(500))
        // A restart counts as the latest request.
        requests.restarted(600)
        assertFalse(requests.dropped(700))
    }

    @Test
    fun keyFramesAreFoundInAnnexB() {
        fun au(vararg nals: Int) = nals.flatMap { listOf(0, 0, 0, 1, it, 0x88, 0x84) }.map { it.toByte() }.toByteArray()
        // H.264: SPS, PPS, IDR slice.
        assertTrue(KeyFrameRequests.isKeyFrame(au(0x67, 0x68, 0x65), hevc = false))
        // H.264: a non-IDR slice, with an AUD.
        assertFalse(KeyFrameRequests.isKeyFrame(au(0x09, 0x41), hevc = false))
        // HEVC: VPS, SPS, PPS, IDR_W_RADL (19); a trailing picture (1) is not.
        assertTrue(KeyFrameRequests.isKeyFrame(au(0x40, 0x42, 0x44, 19 shl 1), hevc = true))
        assertTrue(KeyFrameRequests.isKeyFrame(au(21 shl 1), hevc = true))
        assertFalse(KeyFrameRequests.isKeyFrame(au(1 shl 1), hevc = true))
        assertFalse(KeyFrameRequests.isKeyFrame(byteArrayOf(0, 0, 1), hevc = false))
        assertFalse(KeyFrameRequests.isKeyFrame(ByteArray(0), hevc = false))
    }
}
