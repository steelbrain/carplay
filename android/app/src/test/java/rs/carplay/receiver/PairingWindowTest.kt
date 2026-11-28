package rs.carplay.receiver

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PairingWindowTest {
    /** An adapter name and its saved copy, as Android and SharedPreferences would hold them. */
    private class FakeNames(var name: String? = "Pixel Tablet", var refuse: Boolean = false) : PairingWindow.Names {
        val renames = mutableListOf<String>()
        override var saved: PairingWindow.Saved? = null

        override fun current(): String? = name

        override fun set(name: String): Boolean {
            if (refuse) return false
            this.name = name
            renames += name
            return true
        }
    }

    @Test
    fun renamesOnlyWhileOpenAndRestoresAfterBondAndIdentification() {
        val names = FakeNames()
        val window = PairingWindow(names)
        val open = window.open("My Car", now = 0)
        assertTrue(open.renamed)
        assertEquals("My Car", open.shownName)
        assertEquals("My Car", names.name)
        assertEquals(PairingWindow.Saved("Pixel Tablet", "My Car"), names.saved)

        // A phone that was bonded before identifies: not the new one, the window stays.
        assertNull(window.identified("aa:bb:cc:00:00:01"))
        // The new phone bonds, then identifies (either order closes it).
        assertNull(window.bonded("AA:BB:CC:00:00:02"))
        assertEquals("My Car", names.name)
        assertEquals(PairingWindow.Closed.PAIRED, window.identified("aa:bb:cc:00:00:02"))
        assertNull(window.open)
        assertEquals("Pixel Tablet", names.name)
        assertNull(names.saved)

        // Identification first, then the bond broadcast.
        window.open("My Car", now = 0)
        assertNull(window.identified("AA:BB:CC:00:00:03"))
        assertEquals(PairingWindow.Closed.PAIRED, window.bonded("AA:BB:CC:00:00:03"))
        assertEquals("Pixel Tablet", names.name)
    }

    @Test
    fun timesOutAndOpeningAgainExtends() {
        val names = FakeNames()
        val window = PairingWindow(names, timeoutMs = 180_000)
        window.open("My Car", now = 1_000)
        assertNull(window.tick(100_000))
        // Opening again keeps the saved name and moves the deadline.
        assertEquals(250_000L, window.open("My Car", now = 70_000).deadline)
        assertEquals(PairingWindow.Saved("Pixel Tablet", "My Car"), names.saved)
        assertNull(window.tick(181_000))
        assertEquals(PairingWindow.Closed.TIMED_OUT, window.tick(250_000))
        assertEquals("Pixel Tablet", names.name)
        assertEquals(listOf("My Car", "Pixel Tablet"), names.renames)
        // Closed: later events change nothing.
        assertNull(window.tick(400_000))
        assertNull(window.bonded("AA:BB:CC:00:00:02"))
        assertNull(window.close())
    }

    @Test
    fun cancelRestores() {
        val names = FakeNames()
        val window = PairingWindow(names)
        window.open("My Car", now = 0)
        assertEquals(PairingWindow.Closed.CANCELLED, window.close())
        assertEquals("Pixel Tablet", names.name)
        assertNull(names.saved)
    }

    @Test
    fun refusedRenameLeavesTheNameAlone() {
        val names = FakeNames(refuse = true)
        val window = PairingWindow(names)
        val open = window.open("My Car", now = 0)
        assertFalse(open.renamed)
        assertTrue(open.renameRefused)
        assertEquals("Pixel Tablet", open.shownName)
        assertNull(names.saved)
        window.close()
        assertEquals("Pixel Tablet", names.name)

        // Unreadable name (no permission): no rename either, since it could not be put back.
        val unreadable = FakeNames(name = null)
        val open2 = PairingWindow(unreadable).open("My Car", now = 0)
        assertFalse(open2.renamed)
        assertTrue(unreadable.renames.isEmpty())
    }

    @Test
    fun alreadyNamedLikeTheReceiverIsNotRenamed() {
        val names = FakeNames(name = "My Car")
        val open = PairingWindow(names).open("My Car", now = 0)
        assertFalse(open.renamed)
        assertFalse(open.renameRefused)
        assertEquals("My Car", open.shownName)
        assertNull(names.saved)
    }

    @Test
    fun repairPutsBackANameAfterACrash() {
        // The app died with the window open: the name is still the receiver's, the saved one is stored.
        val names = FakeNames(name = "My Car")
        names.saved = PairingWindow.Saved("Pixel Tablet", "My Car")
        assertEquals("Pixel Tablet", PairingWindow(names).repair())
        assertEquals("Pixel Tablet", names.name)
        assertNull(names.saved)

        // Nothing saved: nothing to do.
        assertNull(PairingWindow(names).repair())

        // The user renamed the device since: theirs stays, the saved copy goes.
        val renamed = FakeNames(name = "Dashboard")
        renamed.saved = PairingWindow.Saved("Pixel Tablet", "My Car")
        assertNull(PairingWindow(renamed).repair())
        assertEquals("Dashboard", renamed.name)
        assertNull(renamed.saved)

        // Android refuses now (Bluetooth off): kept for the next start.
        val off = FakeNames(name = "My Car", refuse = true)
        off.saved = PairingWindow.Saved("Pixel Tablet", "My Car")
        assertNull(PairingWindow(off).repair())
        assertEquals(PairingWindow.Saved("Pixel Tablet", "My Car"), off.saved)

        // Opening a window repairs first, so the device's own name is the one saved again.
        off.refuse = false
        val window = PairingWindow(off)
        window.open("My Car", now = 0)
        assertEquals(PairingWindow.Saved("Pixel Tablet", "My Car"), off.saved)
        window.close()
        assertEquals("Pixel Tablet", off.name)
    }

    @Test
    fun usableAddresses() {
        assertEquals("F0:99:B6:12:34:56", BluetoothAddresses.usable("f0:99:b6:12:34:56"))
        assertNull(BluetoothAddresses.usable(null))
        assertNull(BluetoothAddresses.usable(""))
        assertNull(BluetoothAddresses.usable("02:00:00:00:00:00"))
        assertNull(BluetoothAddresses.usable("00:00:00:00:00:00"))
        assertNull(BluetoothAddresses.usable("FF:FF:FF:FF:FF:FF"))
        assertEquals("09:00:00:BB:BB:BB", BluetoothAddresses.usable("09:00:00:bb:bb:bb"))
        assertNull(BluetoothAddresses.usable("F0:99:B6:12:34"))
        assertNull(BluetoothAddresses.usable("F0-99-B6-12-34-56"))
    }
}
