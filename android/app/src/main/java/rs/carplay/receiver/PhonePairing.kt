package rs.carplay.receiver

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothManager
import android.content.Context
import android.os.Handler
import android.os.SystemClock
import android.util.Log
import androidx.core.content.edit

/**
 * Pairing a new iPhone, run by the service after "Pair a new iPhone": the [PairingWindow]
 * around the device's Bluetooth name, while Android's own dialog has made the device visible
 * for [VISIBLE_SECONDS] (apps cannot make it visible otherwise). The iPhone finds it under
 * Settings > General > CarPlay or Settings > Bluetooth and starts the bond.
 *
 * The window closes when a phone that bonded inside it completes iAP2 identification, after
 * [PairingWindow.TIMEOUT_MS], on cancel, or when the receiver stops. Thread-safe.
 */
@SuppressLint("MissingPermission") // Each call checks its permission first or catches SecurityException.
class PhonePairing(
    context: Context,
    private val handler: Handler,
    /** A pairing waits for its code to be confirmed ([Bonding.busy]): the window does not close. */
    private val holding: () -> Boolean = { false },
) {
    private val adapter: BluetoothAdapter? = context.getSystemService(BluetoothManager::class.java)?.adapter
    private val window = PairingWindow(names(context, adapter))
    private val timeout = Runnable { tick() }

    /**
     * Android made the device visible: opens the window (or extends it), and the device shows
     * [receiverName] if Android allows.
     */
    @Synchronized
    fun visible(receiverName: String) {
        val unavailable = when {
            adapter == null -> "This device has no Bluetooth"
            !adapter.isEnabled -> "Bluetooth is off"
            else -> null
        }
        if (unavailable != null && window.open == null) {
            log("pairing: $unavailable")
            AppState.updatePairing { PairingStatus(open = false, unavailable = unavailable) }
            return
        }
        val wasOpen = window.open != null
        val open = window.open(receiverName, SystemClock.elapsedRealtime())
        // The receiver lets an iPhone it has no pairing for pair only now.
        Native.pairingWindow(true)
        if (!wasOpen) {
            val shown = open.shownName?.let { "“$it”" } ?: "its own name"
            log(
                when {
                    open.renamed -> "pairing window open: Bluetooth name “$receiverName” for up to ${PairingWindow.TIMEOUT_MS / 60_000} minutes"
                    open.renameRefused -> "pairing window open: Android did not allow renaming; Bluetooth shows $shown"
                    else -> "pairing window open: Bluetooth already shows $shown"
                },
            )
        }
        AppState.updatePairing { previous ->
            PairingStatus(
                open = true,
                deadline = open.deadline,
                shownName = open.shownName,
                renameRefused = open.renameRefused,
                renamed = open.renamed,
                phone = if (wasOpen) previous?.phone else null,
                bonded = wasOpen && previous?.bonded == true,
            )
        }
        handler.removeCallbacks(timeout)
        handler.postDelayed(timeout, open.deadline - SystemClock.elapsedRealtime())
    }

    /** A bond changed (from the iPhone, or from Android's Bluetooth settings). */
    @Synchronized
    fun bondChanged(device: BluetoothDevice, state: Int) {
        if (window.open == null || state != BluetoothDevice.BOND_BONDED) return
        val address = device.address.uppercase()
        log("pairing: $address bonded; waiting for it to talk iAP2")
        val name = runCatching { device.name }.getOrNull() ?: "iPhone"
        val closed = window.bonded(address, SystemClock.elapsedRealtime())
        val deadline = window.open?.deadline
        AppState.updatePairing {
            it?.copy(phone = FoundPhone(address, name, true), bonded = true, deadline = deadline ?: it.deadline)
        }
        if (closed != null) {
            finish(closed)
        } else if (deadline != null) {
            handler.removeCallbacks(timeout)
            handler.postDelayed(timeout, deadline - SystemClock.elapsedRealtime())
        }
    }

    /** A phone completed iAP2 identification over Bluetooth (an event from Rust). */
    @Synchronized
    fun identified(address: String) {
        window.identified(address)?.let { finish(it) }
    }

    /** Closes the window by request; the device gets its own name back. */
    @Synchronized
    fun cancel() {
        window.close(PairingWindow.Closed.CANCELLED)?.let { finish(it) }
    }

    @Synchronized
    private fun tick() {
        val now = SystemClock.elapsedRealtime()
        val closed = window.tick(now, holding())
        if (closed != null) {
            finish(closed)
            return
        }
        // Held past its deadline while a code waits to be confirmed: look again shortly.
        val deadline = window.open?.deadline ?: return
        if (now >= deadline) {
            if (!held) log("pairing: the window stays open while the code waits to be confirmed")
            held = true
            handler.postDelayed(timeout, HOLD_RECHECK_MS)
        } else {
            held = false
            handler.postDelayed(timeout, deadline - now)
        }
    }

    /** The window is past its deadline, held open by a pairing (logged once). */
    private var held = false

    private fun finish(reason: PairingWindow.Closed) {
        handler.removeCallbacks(timeout)
        Native.pairingWindow(false)
        // The next window held open is logged again.
        held = false
        val name = runCatching { adapter?.name }.getOrNull()
        val how = when (reason) {
            PairingWindow.Closed.PAIRED -> "a new iPhone paired"
            PairingWindow.Closed.TIMED_OUT -> "timed out"
            PairingWindow.Closed.CANCELLED -> "cancelled"
        }
        log("pairing window closed ($how); Bluetooth name “$name”")
        AppState.updatePairing { it?.copy(open = false, ended = reason) }
    }

    private fun log(line: String) {
        Log.i(TAG, line)
        AppState.log("I $line")
    }

    companion object {
        private const val TAG = "carplay-pair"
        private const val PREFS = "bluetooth"

        /** How long Android's dialog is asked to make the device visible: the whole window. */
        const val VISIBLE_SECONDS = (PairingWindow.TIMEOUT_MS / 1000).toInt()

        /** How often a window held past its deadline looks again. */
        private const val HOLD_RECHECK_MS = 1_000L

        /** The adapter's name, and the saved name kept in SharedPreferences (written at once). */
        @SuppressLint("MissingPermission")
        private fun names(context: Context, adapter: BluetoothAdapter?) = object : PairingWindow.Names {
            private val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

            override fun current(): String? = try {
                adapter?.takeIf { it.isEnabled }?.name
            } catch (_: SecurityException) {
                null
            }

            override fun set(name: String): Boolean = try {
                adapter?.takeIf { it.isEnabled }?.setName(name) == true
            } catch (e: SecurityException) {
                Log.w(TAG, "rename refused", e)
                false
            }

            override var saved: PairingWindow.Saved?
                get() {
                    val original = prefs.getString("savedName", null) ?: return null
                    val shown = prefs.getString("shownName", null) ?: return null
                    return PairingWindow.Saved(original, shown)
                }
                set(value) = prefs.edit(commit = true) {
                    if (value == null) {
                        remove("savedName")
                        remove("shownName")
                    } else {
                        putString("savedName", value.original)
                        putString("shownName", value.shown)
                    }
                }
        }

        /**
         * At start-up: if the app died while the device had the receiver's name, gives it its own
         * name back (or tries again at the next start if Bluetooth is off).
         */
        fun repair(context: Context) {
            val adapter = context.getSystemService(BluetoothManager::class.java)?.adapter
            val restored = runCatching { PairingWindow(names(context, adapter)).repair() }.getOrNull() ?: return
            Log.i(TAG, "Bluetooth name “$restored” put back (the app stopped during pairing)")
            AppState.log("I Bluetooth name “$restored” put back (the app stopped during pairing)")
        }

        /** This device's real Bluetooth address as Android last revealed it, if ever. */
        fun knownAddress(context: Context): String? =
            BluetoothAddresses.usable(context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getString("address", null))

        /** Keeps an address Android revealed (getAddress() or BLUETOOTH_ADDRESS_CHANGED). */
        fun rememberAddress(context: Context, address: String) {
            context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit { putString("address", address) }
        }
    }
}
