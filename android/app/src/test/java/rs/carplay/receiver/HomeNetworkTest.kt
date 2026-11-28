package rs.carplay.receiver

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Home-network mode: which saved password applies, and the report's words for its origin. */
class HomeNetworkTest {
    @Test
    fun aPasswordKeptForAnotherNetworkDoesNotApply() {
        assertTrue(SharedNetwork.savedPasswordApplies("Home", "Home"))
        assertFalse(SharedNetwork.savedPasswordApplies("Home", "Cafe"))
        // Saved before networks were recorded, or the name is not known here (Ethernet).
        assertTrue(SharedNetwork.savedPasswordApplies("", "Cafe"))
        assertTrue(SharedNetwork.savedPasswordApplies("Home", null))
    }

    @Test
    fun theReportNamesEachPath() {
        assertEquals("name from Android (WifiInfo), password from the iPhone", SharedNetwork.describe("host", "device"))
        assertEquals("name typed, password skipped (sent empty)", SharedNetwork.describe("settings", "unknown"))
        assertEquals("name asked of the iPhone, password asked of the iPhone", SharedNetwork.describe(null, null))
    }
}
