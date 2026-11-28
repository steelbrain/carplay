package rs.carplay.receiver

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager
import androidx.core.content.ContextCompat
import androidx.core.content.edit

/**
 * The receiver coming back by itself after Android ended the app's process while it ran: to
 * free memory, after a crash, or to update the app.
 *
 * The receiver records that it runs from its start until it stops ([started], [stopped]): the
 * user closed the app, or it stopped by itself. The end of the process stops nothing, so the
 * record outlives it. Android then starts the service again (START_STICKY; [ReceiverService]
 * gets no intent), and [decide] says whether the receiver starts with it. After an update,
 * [BootReceiver] starts it if it ran. A boot clears the record, as it ended whatever ran before.
 *
 * It stays stopped when the user closed the app ([Closing]), when a permission it had was
 * revoked since (Android ends the app's process for that), and after [MAX_RESTARTS] such
 * starts within [WINDOW_MS], so a receiver that keeps ending (a crash at each start) is not
 * started over and over. Opening a screen of the app starts it as usual.
 */
object Revival {
    private const val PREFS = "app"
    private const val RUNNING = "receiverRunning"
    private const val PERMISSIONS = "receiverPermissions"
    private const val RESTARTS = "receiverRestarts"

    /** At most this many starts after the process ended, within [WINDOW_MS]. */
    const val MAX_RESTARTS = 3
    const val WINDOW_MS = 10 * 60_000L

    /** The runtime permissions the receiver uses; one an Android version does not have is never granted there. */
    @SuppressLint("InlinedApi") // Names only, checked on any version (see above).
    private val RUNTIME_PERMISSIONS = listOf(
        Manifest.permission.BLUETOOTH_CONNECT,
        Manifest.permission.BLUETOOTH_SCAN,
        Manifest.permission.BLUETOOTH_ADVERTISE,
        Manifest.permission.NEARBY_WIFI_DEVICES,
        Manifest.permission.ACCESS_FINE_LOCATION,
        Manifest.permission.ACCESS_COARSE_LOCATION,
        Manifest.permission.ACCESS_BACKGROUND_LOCATION,
        Manifest.permission.POST_NOTIFICATIONS,
        Manifest.permission.RECORD_AUDIO,
    )

    /** What the service started again with no intent does. */
    enum class Decision {
        /** Start the receiver again, from the background. */
        START,

        /** Stay stopped: the user closed the app ([Closing]). */
        CLOSED,

        /** Nothing to bring back: the receiver was not running, or runs already. */
        NONE,

        /** Stay stopped: a permission the receiver had was revoked. */
        REVOKED,

        /** Stay stopped: it was started again [MAX_RESTARTS] times within [WINDOW_MS]. */
        TOO_MANY,
    }

    /**
     * Whether the receiver starts again now that Android started its service again: it ran,
     * the user has not closed the app, none of its permissions was [revoked], and fewer than
     * [MAX_RESTARTS] of the [restarts] (`SystemClock.elapsedRealtime()`) are [recent].
     */
    fun decide(closedByUser: Boolean, running: Boolean, run: Run, revoked: Collection<String>, restarts: List<Long>, now: Long): Decision = when {
        closedByUser -> Decision.CLOSED
        !running || run != Run.STOPPED -> Decision.NONE
        revoked.isNotEmpty() -> Decision.REVOKED
        recent(restarts, now).size >= MAX_RESTARTS -> Decision.TOO_MANY
        else -> Decision.START
    }

    /** The [restarts] within [WINDOW_MS] before [now]; one after it is from before a reboot. */
    fun recent(restarts: List<Long>, now: Long): List<Long> = restarts.filter { it <= now && now - it < WINDOW_MS }

    /** The stored form of [restarts]; [parse] reads it, skipping anything that is not a time. */
    fun format(restarts: List<Long>): String = restarts.joinToString(",")

    fun parse(text: String?): List<Long> = text.orEmpty().split(',').mapNotNull { it.trim().toLongOrNull() }

    /** Whether the receiver ran when the app's process last ended (see [started]). */
    fun running(context: Context): Boolean = prefs(context).getBoolean(RUNNING, false)

    /**
     * Whether the receiver ran when the update ended the old app's process; when that version
     * kept no record (it came before this one), [startOnBoot]: it then started the receiver
     * after every update on head units, and on TVs never.
     */
    fun ranBeforeUpdate(context: Context, startOnBoot: Boolean): Boolean =
        ranBeforeUpdate(prefs(context).takeIf { it.contains(RUNNING) }?.getBoolean(RUNNING, false), startOnBoot)

    fun ranBeforeUpdate(recorded: Boolean?, startOnBoot: Boolean): Boolean = recorded ?: startOnBoot

    /**
     * The receiver starts: from now on it comes back after the process ends. [byUser]: from a
     * screen of the app, which also forgets the starts after earlier ends.
     */
    fun started(context: Context, byUser: Boolean) {
        prefs(context).edit(commit = true) {
            putBoolean(RUNNING, true)
            putStringSet(PERMISSIONS, granted(context))
            if (byUser) remove(RESTARTS)
        }
    }

    /** The receiver stopped (or stays stopped): nothing to bring back. Recorded as false, not removed ([ranBeforeUpdate]). */
    fun stopped(context: Context) {
        val prefs = prefs(context)
        if (prefs.getBoolean(RUNNING, true) || prefs.contains(PERMISSIONS) || prefs.contains(RESTARTS)) {
            prefs.edit(commit = true) {
                putBoolean(RUNNING, false)
                remove(PERMISSIONS)
                remove(RESTARTS)
            }
        }
    }

    /** Permissions were granted while it runs: a revocation of those also keeps it stopped. */
    fun noteGranted(context: Context) {
        if (!running(context)) return
        val now = granted(context)
        if (now != prefs(context).getStringSet(PERMISSIONS, null)) prefs(context).edit(commit = true) { putStringSet(PERMISSIONS, now) }
    }

    /** The permissions the receiver had at its start (or was granted since) that it no longer has. */
    fun revoked(context: Context): List<String> {
        val had = prefs(context).getStringSet(PERMISSIONS, null).orEmpty()
        return had.filter { !isGranted(context, it) }.sorted()
    }

    fun restarts(context: Context): List<Long> = parse(prefs(context).getString(RESTARTS, null))

    /** A start after the process ended, at [now]: kept with the other recent ones. */
    fun noteRestart(context: Context, now: Long) {
        val kept = recent(restarts(context), now) + now
        prefs(context).edit(commit = true) { putString(RESTARTS, format(kept)) }
    }

    private fun granted(context: Context): Set<String> = RUNTIME_PERMISSIONS.filter { isGranted(context, it) }.toSet()

    private fun isGranted(context: Context, permission: String) =
        ContextCompat.checkSelfPermission(context, permission) == PackageManager.PERMISSION_GRANTED

    private fun prefs(context: Context) = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
}
