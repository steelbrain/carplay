package rs.carplay.receiver

/**
 * Android's half of pairing an iPhone, as the Bluetooth stack's broadcasts show it: which
 * pairings wait for the user to confirm the code on this device, and which ended without a bond.
 *
 * An iPhone pairs by numeric comparison, and both devices ask their user to confirm the code.
 * This app cannot confirm it for the user: `BluetoothDevice.setPairingConfirmation` needs
 * `BLUETOOTH_PRIVILEGED`, so Android's own dialog asks (AOSP Settings
 * `BluetoothPairingController.onPair`). The Linux receiver's agent confirms at once
 * (`carplay-bluetooth` `agent.rs`), so there the iPhone always confirms last. Here the user may
 * confirm on the iPhone first; Android's dialog then waits, nothing tells the app about the
 * iPhone's answer (the dialog closes only on a bond state of bonded or none, or a pairing cancel:
 * `BluetoothPairingDialog`), and the stack answers no by itself after 35 s
 * (`BTM_SEC_TIMEOUT_VALUE`, `btm_sec_pairing_timeout`). While a pairing waits ([busy]) the
 * receiver calls no phone and the pairing window stays open; a pairing that ends without a bond
 * is kept as [failure] for the home screen to say what to do.
 *
 * Bond states are `BluetoothDevice.BOND_*`. Thread-safe; times are milliseconds on a monotonic
 * clock.
 */
class Bonding(private val pendingMs: Long = PENDING_MS) {
    /** A pairing that ended without a bond: the phone, its name if known, and Android's reason. */
    data class Failure(val address: String, val name: String?, val reason: Int)

    /** What came of a pairing. */
    enum class Outcome { BONDED, FAILED }

    /** Phones pairing now (bonding, or waiting for the code to be confirmed), and since when. */
    private val pending = HashMap<String, Long>()

    /** Names seen while phones paired (Android may not give one when the bond ends). */
    private val names = HashMap<String, String>()

    /** The last pairing that ended without a bond, until another pairing starts or succeeds. */
    @get:Synchronized
    var failure: Failure? = null
        private set

    /** Android asks the user to confirm a pairing with [address] (`ACTION_PAIRING_REQUEST`). */
    @Synchronized
    fun requested(address: String, name: String?, now: Long) {
        val a = address.uppercase()
        pending[a] = now
        if (name != null) names[a] = name
        failure = null
    }

    /**
     * A bond state changed (`ACTION_BOND_STATE_CHANGED`, with `EXTRA_PREVIOUS_BOND_STATE` and,
     * for none, Android's hidden `EXTRA_UNBOND_REASON`). Returns what came of a pairing: bonded,
     * or failed when a pairing (bonding, or a request seen) ended in none. A bond removed later is
     * neither.
     */
    @Synchronized
    fun changed(address: String, name: String?, state: Int, previous: Int, reason: Int, now: Long): Outcome? {
        val a = address.uppercase()
        return when (state) {
            BOND_BONDING -> {
                pending.putIfAbsent(a, now)
                if (name != null) names[a] = name
                null
            }
            BOND_BONDED -> {
                pending.remove(a)
                names.remove(a)
                failure = null
                Outcome.BONDED
            }
            BOND_NONE -> {
                val pairing = pending.remove(a) != null
                val seen = names.remove(a)
                val known = name ?: seen
                if (pairing || previous == BOND_BONDING) {
                    failure = Failure(a, known, reason)
                    Outcome.FAILED
                } else {
                    null
                }
            }
            else -> null
        }
    }

    /**
     * Whether a pairing is under way: started less than [pendingMs] ago and not yet bonded or
     * ended. (Longer than Android's own 35 s, so a lost broadcast cannot hold the receiver up.)
     */
    @Synchronized
    fun busy(now: Long): Boolean {
        pending.values.removeAll { now - it >= pendingMs }
        return pending.isNotEmpty()
    }

    /** A phone completed iAP2 identification, or a new pairing window opened. */
    @Synchronized
    fun clearFailure() {
        failure = null
    }

    companion object {
        /** How long a pairing counts as under way without news from Android. */
        const val PENDING_MS = 60_000L

        // BluetoothDevice.BOND_* (public API), here so the JVM tests need no Android classes.
        const val BOND_NONE = 10
        const val BOND_BONDING = 11
        const val BOND_BONDED = 12

        /** `BluetoothDevice.EXTRA_UNBOND_REASON`: a hidden extra of `ACTION_BOND_STATE_CHANGED`. */
        const val EXTRA_UNBOND_REASON = "android.bluetooth.device.extra.REASON"

        /** `BluetoothDevice.UNBOND_REASON_*` (system API), for the log and the home screen's details. */
        fun reasonName(reason: Int): String = when (reason) {
            0 -> "no reason given"
            1 -> "AUTH_FAILED"
            2 -> "AUTH_REJECTED"
            3 -> "AUTH_CANCELED"
            4 -> "REMOTE_DEVICE_DOWN"
            5 -> "DISCOVERY_IN_PROGRESS"
            6 -> "AUTH_TIMEOUT"
            7 -> "REPEATED_ATTEMPTS"
            8 -> "REMOTE_AUTH_CANCELED"
            9 -> "REMOVED"
            else -> "unknown"
        } + " ($reason)"
    }
}
