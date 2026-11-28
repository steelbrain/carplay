package rs.carplay.receiver

import android.app.ActivityManager
import android.content.Context
import androidx.core.content.edit

/**
 * When the user has closed the app, and what that means for the receiver.
 *
 * Leaving the app with Home or Back does not close it: the receiver keeps running, so a head
 * unit brings CarPlay up by itself when the iPhone comes back (and Android 12 and later move a
 * root activity to the background on Back instead of finishing it). The user closes the app
 * with Quit (Settings), by removing the app's last task from Recents, or with Stop in the
 * notification. Each stops the receiver and everything it runs: the Wi-Fi network, the
 * Bluetooth service and its calls to paired iPhones, Bonjour.
 *
 * A closed app stays closed when the device restarts, the app is updated, or Android ends its
 * process: [BootReceiver] and [Revival] start the receiver only if the user did not close it.
 * Opening a screen of the app starts the receiver again, which clears that.
 */
object Closing {
    private const val PREFS = "app"
    private const val CLOSED = "closedByUser"

    /**
     * Whether removing the task whose root activity is [removed] closes the app: no other task
     * of the app is left. [remaining] are the root activities of the app's tasks as Android
     * lists them during the removal, which may still include the removed one.
     */
    fun lastTask(removed: String?, remaining: List<String?>): Boolean =
        remaining.none { it != null && it != removed }

    /**
     * The root activities of the app's tasks that still hold an activity. Android lists recent
     * tasks whose activities have all finished too (a CarPlay screen that closed when the phone
     * left); those are not open.
     */
    fun appTasks(context: Context): List<String?> = runCatching {
        context.getSystemService(ActivityManager::class.java)?.appTasks.orEmpty().mapNotNull { task ->
            // A task that went away meanwhile throws.
            runCatching { task.taskInfo?.takeIf { it.numActivities > 0 }?.baseIntent?.component?.className }.getOrNull()
        }
    }.getOrDefault(emptyList())

    /** Whether the user closed the app and has not opened it since. */
    fun closedByUser(context: Context): Boolean = prefs(context).getBoolean(CLOSED, false)

    fun setClosedByUser(context: Context, closed: Boolean) {
        if (closedByUser(context) != closed) prefs(context).edit(commit = true) { putBoolean(CLOSED, closed) }
    }

    private fun prefs(context: Context) = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
}
