package rs.carplay.receiver

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Pairing an iPhone whose code waits to be confirmed on this device: [Bonding], the pairing
 * window held open ([PairingWindow.tick]), and what the home screen says when it fails.
 */
class BondingTest {
    private val phone = "aa:bb:cc:dd:ee:01"
    private val none = Bonding.BOND_NONE
    private val bonding = Bonding.BOND_BONDING
    private val bonded = Bonding.BOND_BONDED

    @Test
    fun theConstantsAreAndroids() {
        // BluetoothDevice.BOND_NONE, BOND_BONDING, BOND_BONDED (public API).
        assertEquals(listOf(10, 11, 12), listOf(none, bonding, bonded))
        assertEquals("AUTH_TIMEOUT (6)", Bonding.reasonName(6))
        assertEquals("unknown (-1)", Bonding.reasonName(-1))
    }

    @Test
    fun aPairingWaitingForItsCodeHoldsCallsUntilItEnds() {
        val b = Bonding(pendingMs = 60_000)
        assertFalse(b.busy(0))
        // The iPhone starts the bond; Android asks this device's user to confirm the code.
        assertNull(b.changed(phone, "Anna", bonding, none, -1, now = 0))
        assertTrue(b.busy(1_000))
        b.requested(phone, "Anna", now = 1_000)
        // The iPhone's user confirmed first: nothing comes from Android meanwhile, and the
        // receiver still waits (it calls no phone, the window stays open).
        assertTrue(b.busy(20_000))
        // Confirmed here too: bonded.
        assertEquals(Bonding.Outcome.BONDED, b.changed(phone.uppercase(), "Anna", bonded, bonding, -1, now = 25_000))
        assertFalse(b.busy(25_000))
        assertNull(b.failure)
    }

    @Test
    fun aPairingThatEndsWithoutABondIsKeptUntilTheNextOne() {
        val b = Bonding()
        b.requested(phone, "Anna", now = 0)
        // Android answered no by itself after 35 s, or the iPhone gave up. Android may give no
        // name when the bond ends (the emulator gave none): the one seen earlier is used.
        assertEquals(Bonding.Outcome.FAILED, b.changed(phone, null, none, bonding, 6, now = 35_000))
        assertFalse(b.busy(35_000))
        assertEquals(Bonding.Failure("AA:BB:CC:DD:EE:01", "Anna", 6), b.failure)
        // The next pairing starts: the failure is behind.
        b.requested(phone, null, now = 60_000)
        assertNull(b.failure)
        // A bond that ends without a request seen, straight from bonding, fails too.
        assertEquals(Bonding.Outcome.FAILED, b.changed("AA:BB:CC:DD:EE:02", null, none, bonding, 1, now = 61_000))
        assertEquals("AA:BB:CC:DD:EE:02", b.failure?.address)
        b.clearFailure()
        assertNull(b.failure)
        // A bond removed later (Forget, Android's settings) is no pairing failure.
        assertNull(b.changed("AA:BB:CC:DD:EE:03", null, none, bonded, 9, now = 70_000))
        assertNull(b.failure)
    }

    @Test
    fun aLostBroadcastDoesNotHoldTheReceiverForever() {
        val b = Bonding(pendingMs = 60_000)
        b.requested(phone, null, now = 0)
        assertTrue(b.busy(59_999))
        assertFalse(b.busy(60_000))
    }

    private class FakeNames : PairingWindow.Names {
        var name: String? = "Pixel Tablet"
        override var saved: PairingWindow.Saved? = null
        override fun current(): String? = name
        override fun set(name: String): Boolean {
            this.name = name
            return true
        }
    }

    @Test
    fun theWindowStaysOpenWhileTheCodeWaits() {
        val names = FakeNames()
        val window = PairingWindow(names, timeoutMs = 180_000)
        window.open("My Car", now = 0)
        // The deadline passes while Android's dialog waits: the window and the name stay.
        assertNull(window.tick(180_000, holding = true))
        assertEquals("My Car", names.name)
        // Confirmed late: the bond gives the iPhone time to talk iAP2 before the window closes.
        assertNull(window.bonded(phone, now = 190_000))
        assertEquals(190_000L + PairingWindow.BOND_GRACE_MS, window.open?.deadline)
        assertNull(window.tick(200_000))
        assertEquals(PairingWindow.Closed.PAIRED, window.identified(phone))
        assertEquals("Pixel Tablet", names.name)
        // Not held: it closes at the deadline as before.
        window.open("My Car", now = 0)
        assertEquals(PairingWindow.Closed.TIMED_OUT, window.tick(180_000, holding = false))
    }

    @Test
    fun aBondEarlyInTheWindowKeepsItsDeadline() {
        val window = PairingWindow(FakeNames(), timeoutMs = 180_000)
        window.open("My Car", now = 0)
        assertNull(window.bonded(phone, now = 10_000))
        assertEquals(180_000L, window.open?.deadline)
    }

    private val settings = Settings(
        name = "Car", wifiName = "DIRECT-ab-Car", wifiPassphrase = "secret123", wifiMode = Settings.WIFI_DIRECT,
        homeWifiName = "", homeWifiPassphrase = "", homeWifiPassphraseSkipped = false, homeWifiPassphraseSsid = "",
        homeWifiPassphraseFromPhone = false, homeWifiNameFromPhone = false, overrideSize = false, overrideWidth = 1280,
        overrideHeight = 720, inputMode = Settings.INPUT_TOUCH, knobLayout = Settings.LAYOUT_ROTATE, verboseLog = false,
    )
    private val device = HomeModel.Device(
        tv = false, dark = true, bluetoothPresent = true, bluetoothOn = true, overlayAllowed = true,
        developmentIdentity = false, backgroundLocationNeeded = false,
    )

    private fun model(status: ReceiverStatus, pairing: PairingStatus? = null, device: HomeModel.Device = this.device) =
        HomeModel.build(
            HomeModel.Inputs(
                status = status, pairing = pairing, phones = emptyList(), bondedNames = emptyMap(), settings = settings,
                automaticSize = null, device = device, now = 0,
            ),
        )

    @Test
    fun theHomeScreenSaysWhatToDoWhenPairingFails() {
        val running = ReceiverStatus(run = Run.RUNNING, wifi = Part(true, "ok"), bluetooth = Part(true, "Ready"))
        assertTrue(model(running).findings.none { it.id == "pairing-failed" })
        val failed = running.copy(pairingFailure = Bonding.Failure("AA:BB:CC:DD:EE:01", "Anna’s iPhone", 6))
        val finding = model(failed, PairingStatus(open = true, shownName = "My Car")).findings.single()
        assertEquals("pairing-failed", finding.id)
        assertEquals(Message("android.finding.pairing-failed.title-named", "phone" to "Anna’s iPhone"), finding.title)
        // Forget it on the iPhone (it may hold a pairing this device does not), under the name
        // it listed, then pair again, confirming here first.
        assertEquals(Message("android.finding.pairing-failed.detail.car", "name" to "My Car"), finding.detail)
        assertNull(finding.fix)
        assertEquals("Android’s bond with AA:BB:CC:DD:EE:01 ended: AUTH_TIMEOUT (6)", finding.technical)
        // Without a name; on a TV; the window closed (the receiver name, which it showed).
        val tv = model(failed.copy(pairingFailure = Bonding.Failure("AA:BB:CC:DD:EE:01", null, 1)), device = device.copy(tv = true))
        val other = tv.findings.single()
        assertEquals(Message("android.finding.pairing-failed.title"), other.title)
        assertEquals(Message("android.finding.pairing-failed.detail.tv", "name" to "Car"), other.detail)
        // The code card tells Rust to say "tap Pair here first".
        assertTrue(model(running.copy(pairingCode = "123456")).json().contains("\"confirmCodeHere\":true"))
    }
}
