package rs.carplay.receiver

/**
 * The device's Bluetooth name while a new iPhone pairs.
 * Outside the window the device keeps its own name; CarPlay still shows the receiver name,
 * which goes to the iPhone inside iAP2 and `/info`. While the window is open the device takes the
 * receiver name, so the iPhone's Bluetooth list and pairing prompt show it too.
 *
 * The name it replaced is saved (in [Names.saved], kept across process death) before renaming,
 * and put back when the window closes: when a phone that bonded during the window completes iAP2
 * identification, at the timeout, or on cancel. [repair] puts it back at the next start if the
 * app died with the window open. If Android refuses the new name, nothing is renamed.
 *
 * Pure logic, called from one thread; [Names] does the Bluetooth calls. Times are milliseconds
 * on any monotonic clock.
 */
class PairingWindow(private val names: Names, private val timeoutMs: Long = TIMEOUT_MS) {
    /** The adapter's name, and storage for the name saved while the device is renamed. */
    interface Names {
        /** The device's Bluetooth name now, or null when it cannot be read. */
        fun current(): String?

        /** Renames the device; false when Android refused. */
        fun set(name: String): Boolean

        /** The saved name, while the device is (or may be) renamed. */
        var saved: Saved?
    }

    /** The device's own name, and the name it was given for the window. */
    data class Saved(val original: String, val shown: String)

    /** Why the window closed. */
    enum class Closed { PAIRED, TIMED_OUT, CANCELLED }

    /** The open window. */
    data class Open(
        /** When it closes by itself. */
        val deadline: Long,
        /** What iPhones see in their Bluetooth list now, if known. */
        val shownName: String?,
        /** The device was renamed for the window (and is renamed back when it closes). */
        val renamed: Boolean,
        /** Android refused the receiver name; the device keeps its own. */
        val renameRefused: Boolean,
        /** Phones that bonded while the window was open. */
        val bonded: Set<String> = emptySet(),
        /** Phones that completed iAP2 identification while the window was open. */
        val identified: Set<String> = emptySet(),
    )

    /** The window, or null when closed. */
    var open: Open? = null
        private set

    /**
     * At start-up: puts back the device's name if a previous run renamed it and did not finish
     * (the app died mid-window). Leaves a name the user changed since. Returns the name put back.
     */
    fun repair(): String? {
        if (open != null) return null
        val saved = names.saved ?: return null
        return restore(saved)
    }

    /** Opens the window, or extends it; the device shows [receiverName] if Android allows. */
    fun open(receiverName: String, now: Long): Open {
        open?.let { current ->
            return current.copy(deadline = now + timeoutMs).also { open = it }
        }
        // A name left from a run that died mid-window goes back first, so it is the one saved.
        names.saved?.let { restore(it) }
        val current = names.current()
        val window = when {
            current == null -> Open(now + timeoutMs, null, renamed = false, renameRefused = true)
            current == receiverName -> Open(now + timeoutMs, current, renamed = false, renameRefused = false)
            else -> {
                // Saved before renaming: a crash in between is repaired at the next start.
                names.saved = Saved(current, receiverName)
                if (names.set(receiverName)) {
                    Open(now + timeoutMs, receiverName, renamed = true, renameRefused = false)
                } else {
                    names.saved = null
                    Open(now + timeoutMs, current, renamed = false, renameRefused = true)
                }
            }
        }
        open = window
        return window
    }

    /**
     * A phone bonded. Returns how the window closed, if this closed it. With [now], the window
     * stays open at least [BOND_GRACE_MS] longer, for the phone to talk iAP2 (a bond confirmed
     * late, after the deadline was held, would otherwise close it at once).
     */
    fun bonded(address: String, now: Long? = null): Closed? {
        val window = open ?: return null
        val a = address.uppercase()
        val deadline = if (now != null) maxOf(window.deadline, now + BOND_GRACE_MS) else window.deadline
        open = window.copy(bonded = window.bonded + a, deadline = deadline)
        return if (a in window.identified) close(Closed.PAIRED) else null
    }

    /** A phone completed iAP2 identification over Bluetooth. Returns how the window closed, if this closed it. */
    fun identified(address: String): Closed? {
        val window = open ?: return null
        val a = address.uppercase()
        open = window.copy(identified = window.identified + a)
        return if (a in window.bonded) close(Closed.PAIRED) else null
    }

    /**
     * Closes the window at its deadline, unless [holding]: a pairing waits for its code to be
     * confirmed ([Bonding.busy]), and the device keeps the name the phone is pairing with until
     * it is done. Returns [Closed.TIMED_OUT] if it closed.
     */
    fun tick(now: Long, holding: Boolean = false): Closed? {
        val window = open ?: return null
        return if (now >= window.deadline && !holding) close(Closed.TIMED_OUT) else null
    }

    /** Closes the window (if open) and puts the device's name back. */
    fun close(reason: Closed = Closed.CANCELLED): Closed? {
        val window = open ?: return null
        open = null
        if (window.renamed) names.saved?.let { restore(it) }
        return reason
    }

    /**
     * Puts [saved] back unless the user renamed the device meanwhile. The saved name is kept when
     * Android refuses, so the next start tries again.
     */
    private fun restore(saved: Saved): String? {
        val current = names.current()
        return when (current) {
            saved.original -> {
                names.saved = null
                null
            }
            saved.shown, null -> if (names.set(saved.original)) {
                names.saved = null
                saved.original
            } else {
                null
            }
            else -> {
                // Renamed by someone else since: theirs stays.
                names.saved = null
                null
            }
        }
    }

    companion object {
        /** How long the window stays open without a phone completing pairing. */
        const val TIMEOUT_MS = 180_000L

        /** How long the window stays open at least after a phone bonded in it. */
        const val BOND_GRACE_MS = 30_000L
    }
}

/** Bluetooth addresses as Android reports them. */
object BluetoothAddresses {
    private val FORMAT = Regex("^([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}$")

    /**
     * [address] in upper case if it can be this device's real address: well formed, and not all
     * zeros, all ones, or Android's `02:00:00:00:00:00` stand-in. Otherwise null. (Bluetooth has
     * no multicast addresses; the emulator's own is `09:00:00:BB:BB:BB`.)
     */
    fun usable(address: String?): String? {
        val a = address?.trim()?.uppercase() ?: return null
        if (!FORMAT.matches(a)) return null
        if (a in setOf("00:00:00:00:00:00", "02:00:00:00:00:00", "FF:FF:FF:FF:FF:FF")) return null
        return a
    }
}
