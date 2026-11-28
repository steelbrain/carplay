package rs.carplay.receiver

import android.view.KeyEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Remote keys to knob codes, and the per-decoder low-latency settings. */
class TvInputTest {
    @Test
    fun remoteKeysPlayTheKnob() {
        assertEquals(Native.KNOB_UP, CarPlayActivity.knobKey(KeyEvent.KEYCODE_DPAD_UP))
        assertEquals(Native.KNOB_RIGHT, CarPlayActivity.knobKey(KeyEvent.KEYCODE_DPAD_RIGHT))
        assertEquals(Native.KNOB_SELECT, CarPlayActivity.knobKey(KeyEvent.KEYCODE_DPAD_CENTER))
        assertEquals(Native.KNOB_SELECT, CarPlayActivity.knobKey(KeyEvent.KEYCODE_ENTER))
        assertEquals(Native.KNOB_BACK, CarPlayActivity.knobKey(KeyEvent.KEYCODE_BACK))
        assertEquals(Native.KNOB_BACK, CarPlayActivity.knobKey(KeyEvent.KEYCODE_BUTTON_B))
        assertEquals(Native.KNOB_HOME, CarPlayActivity.knobKey(KeyEvent.KEYCODE_MENU))
        assertEquals(Native.KNOB_ROTATE_LEFT, CarPlayActivity.knobKey(KeyEvent.KEYCODE_CHANNEL_DOWN))
        assertEquals(Native.KNOB_ROTATE_RIGHT, CarPlayActivity.knobKey(KeyEvent.KEYCODE_CHANNEL_UP))
        // Media keys stay media keys; Home and the assistant never reach an app.
        assertEquals(0, CarPlayActivity.knobKey(KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE))
        assertEquals(0, CarPlayActivity.knobKey(KeyEvent.KEYCODE_HOME))
        assertEquals(0, CarPlayActivity.knobKey(KeyEvent.KEYCODE_ASSIST))
    }

    @Test
    fun amlogicHevcSkipsTheStandardLowLatencyKey() {
        val hevc = DecoderQuirks.lowLatency("c2.amlogic.hevc.decoder", "video/hevc")
        assertFalse(hevc.standardKey)
        assertEquals(listOf("vendor.low-latency.enable"), hevc.vendorKeys)
        val avc = DecoderQuirks.lowLatency("OMX.amlogic.avc.decoder.awesome", "video/avc")
        assertTrue(avc.standardKey)
        assertEquals(listOf("vendor.low-latency.enable"), avc.vendorKeys)
    }

    @Test
    fun mediatekGetsItsVendorKeyAndOthersNothing() {
        val mtk = DecoderQuirks.lowLatency("OMX.MTK.VIDEO.DECODER.AVC", "video/avc")
        assertTrue(mtk.standardKey)
        assertEquals(listOf("vdec-lowlatency"), mtk.vendorKeys)
        val google = DecoderQuirks.lowLatency("c2.android.avc.decoder", "video/avc")
        assertTrue(google.standardKey)
        assertTrue(google.vendorKeys.isEmpty())
        assertNull(google.describe())
        assertEquals("no KEY_LOW_LATENCY + vendor.low-latency.enable", DecoderQuirks.lowLatency("c2.amlogic.hevc.decoder", "video/hevc").describe())
    }
}
