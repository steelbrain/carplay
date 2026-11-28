package rs.carplay.receiver

import android.app.Activity
import android.app.Application
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.content.res.Configuration
import android.os.Bundle

class App : Application() {
    override fun onCreate() {
        super.onCreate()
        // Before any of the app's words are shown, at boot too (BootReceiver).
        AppLanguage.apply(this)
        createChannels(this)
        // The app died while a new iPhone was pairing: give the device its own Bluetooth name back.
        PhonePairing.repair(this)
        registerActivityLifecycleCallbacks(object : ActivityLifecycleCallbacks {
            override fun onActivityStarted(activity: Activity) {
                started++
            }

            override fun onActivityStopped(activity: Activity) {
                started--
            }

            override fun onActivityCreated(activity: Activity, savedInstanceState: Bundle?) {}

            override fun onActivityResumed(activity: Activity) {}

            override fun onActivityPaused(activity: Activity) {}

            override fun onActivitySaveInstanceState(activity: Activity, outState: Bundle) {}

            override fun onActivityDestroyed(activity: Activity) {}
        })
    }

    /** A new system or per-app language (Android then recreates the app's screens). */
    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        AppLanguage.apply(this)
    }

    companion object {
        const val CHANNEL_RECEIVER = "receiver"
        const val CHANNEL_ALERTS = "alerts"

        /**
         * The notification channels, named in the app's language: at the start, and again when the
         * language changes ([AppLanguage.apply]), which renames them in Android's settings.
         */
        fun createChannels(context: Context) {
            val manager = context.getSystemService(NotificationManager::class.java) ?: return
            manager.createNotificationChannel(
                NotificationChannel(CHANNEL_RECEIVER, Message("android.notification.channel").text(), NotificationManager.IMPORTANCE_LOW),
            )
            manager.createNotificationChannel(
                NotificationChannel(CHANNEL_ALERTS, Message("android.notification.channel-alerts").text(), NotificationManager.IMPORTANCE_HIGH),
            )
        }

        @Volatile private var started = 0

        /** Whether one of the app's screens is visible. */
        val foreground: Boolean get() = started > 0
    }
}
