package rs.carplay.receiver

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log

/**
 * Starts the receiver when the device finishes booting, on head units (not TVs), once the app
 * has been opened; and when the app was updated (Android ends the old app's process then,
 * receiver and all), on head units and TVs alike, if the receiver was running ([Revival]).
 * Neither starts it if the user closed the app since ([Closing]: Quit, removed from Recents,
 * or Stop in the notification).
 *
 * Android 12 and later forbid starting foreground services from the background but exempt
 * BOOT_COMPLETED and MY_PACKAGE_REPLACED; the service then starts with the types Android
 * allows there (see [ReceiverService]). Android never sends BOOT_COMPLETED to an app that has
 * not been opened since it was installed or force-stopped.
 */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val action = intent.action
        val boot = action == Intent.ACTION_BOOT_COMPLETED
        if (!boot && action != Intent.ACTION_MY_PACKAGE_REPLACED) return
        val run = AppState.status.value.run
        val startOnBoot = Settings.startOnBoot(context)
        val wasRunning = Revival.ranBeforeUpdate(context, startOnBoot)
        // The power went off with the receiver running: what ran before the boot is over, so a
        // later update does not start it on a TV (unless it is started meanwhile).
        if (boot && run == Run.STOPPED) Revival.stopped(context)
        val decision = decide(
            boot = boot,
            opened = MainActivity.opened(context),
            startOnBoot = startOnBoot,
            closedByUser = Closing.closedByUser(context),
            wasRunning = wasRunning,
            run = run,
        )
        val after = if (boot) "at boot" else "after the app was updated"
        when (decision) {
            Decision.CLOSED -> Log.i(TAG, "not starting $after: the app was closed")
            Decision.START -> {
                Log.i(TAG, "starting the receiver $after")
                AppState.log("I Starting $after")
                runCatching { ReceiverService.start(context, atBoot = true) }.onFailure { Log.w(TAG, "cannot start the receiver", it) }
            }
            Decision.NONE -> {}
        }
    }

    /** What a boot or an update does with the receiver. */
    enum class Decision {
        /** Start it, from the background. */
        START,

        /** Leave it stopped: the user closed the app ([Closing]). */
        CLOSED,

        /**
         * Nothing: the app was never opened, it is a TV booting, the receiver was not running
         * when the app was updated, or it runs already.
         */
        NONE,
    }

    companion object {
        private const val TAG = "carplay-boot"

        /**
         * Whether a [boot] or an update starts the receiver: once the app has been opened, while
         * the user has not closed it, and when it is not running already; at boot only on a
         * device that starts it at power-on ([Settings.startOnBoot]), after an update only if it
         * [wasRunning] when the old app's process ended.
         */
        fun decide(boot: Boolean, opened: Boolean, startOnBoot: Boolean, closedByUser: Boolean, wasRunning: Boolean, run: Run): Decision = when {
            !opened -> Decision.NONE
            boot && !startOnBoot -> Decision.NONE
            closedByUser -> Decision.CLOSED
            !boot && !wasRunning -> Decision.NONE
            run != Run.STOPPED -> Decision.NONE
            else -> Decision.START
        }
    }
}
