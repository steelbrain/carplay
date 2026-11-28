package rs.carplay.receiver

import android.content.Context
import androidx.core.content.edit

/**
 * Keeps the receiver's calls to paired iPhones from making Android ask to pair again and
 * again.
 *
 * The receiver calls bonded phones on the iPhone's iAP2 service with an authenticated RFCOMM
 * socket ([BluetoothLink.dial]): when it starts, and every 15 seconds while no iPhone is
 * connected. If the phone no longer accepts the pairing Android holds for it, the call makes
 * Android pair anew, and Android shows its pairing request (Android's Bluetooth guide: "the
 * Android framework automatically shows a pairing request notification or dialog to the user
 * during the connection procedure"). Android's Settings show it as a dialog when the app that
 * started the bond is in the foreground and as a notification otherwise
 * (`BluetoothPairingRequest`, `LocalBluetoothPreferences.shouldShowDialogInForeground`).
 *
 * A phone whose call led to a pairing request is not called again until it bonds again,
 * reaches the receiver by itself, or loses its bond. The list is kept across restarts.
 * Thread-safe; times are milliseconds on a monotonic clock.
 */
class DialGuard(private val store: Store, private val graceMs: Long = GRACE_MS) {
    /** Where the phones not to call are kept (upper-case addresses). */
    interface Store {
        var addresses: Set<String>
    }

    private var dialing: String? = null
    private var lastDialed: String? = null
    private var lastEnded = 0L

    /** Phones not to call. */
    @get:Synchronized
    val held: Set<String> get() = store.addresses

    /** Whether [address] may be called. */
    @Synchronized
    fun allowed(address: String): Boolean = address.uppercase() !in store.addresses

    /** A call to [address] starts. */
    @Synchronized
    fun dialStarted(address: String) {
        dialing = address.uppercase()
    }

    /** The call to [address] connected or failed. */
    @Synchronized
    fun dialEnded(address: String, now: Long) {
        val a = address.uppercase()
        if (dialing == a) dialing = null
        lastDialed = a
        lastEnded = now
    }

    /**
     * Android asks to pair [address]. Returns true if the receiver's own call caused it (during
     * the call, or up to [graceMs] after it ended): the phone is then not called again. Not while
     * the user pairs a new iPhone ([windowOpen]): the request is that pairing, or a call right
     * after its bond that found the phone without it, which confirming the code mends.
     */
    @Synchronized
    fun pairingRequested(address: String, now: Long, windowOpen: Boolean = false): Boolean {
        if (windowOpen) return false
        val a = address.uppercase()
        val ours = a == dialing || (a == lastDialed && now - lastEnded <= graceMs)
        if (ours && a !in store.addresses) store.addresses = store.addresses + a
        return ours
    }

    /**
     * [address] bonded again, reached the receiver by itself, or lost its bond: it may be
     * called again. Returns whether it was held.
     */
    @Synchronized
    fun clear(address: String): Boolean {
        val a = address.uppercase()
        if (a !in store.addresses) return false
        store.addresses = store.addresses - a
        return true
    }

    companion object {
        /** How long after a call ends a pairing request still counts as its doing. */
        const val GRACE_MS = 5_000L

        private const val PREFS = "bluetooth"
        private const val KEY = "noDial"

        /** The list in the app's preferences (written at once). */
        fun store(context: Context): Store = object : Store {
            private val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

            override var addresses: Set<String>
                get() = prefs.getStringSet(KEY, emptySet()).orEmpty().toSet()
                set(value) = prefs.edit(commit = true) { putStringSet(KEY, value) }
        }
    }
}
