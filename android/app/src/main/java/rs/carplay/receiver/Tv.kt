package rs.carplay.receiver

import android.content.Context
import android.content.pm.PackageManager

/**
 * The device profile. One APK serves head units and TVs; a TV (Android TV, Google TV, Fire
 * TV: `FEATURE_LEANBACK`) gets different setting defaults: the home network instead of a
 * network of the app's own, the remote as a CarPlay knob, no microphone unless one is there.
 */
object Tv {
    /** Fire TV's feature name (Amazon's device documentation). */
    private const val FIRE_TV = "amazon.hardware.fire_tv"

    fun isTv(context: Context): Boolean =
        context.packageManager.hasSystemFeature(PackageManager.FEATURE_LEANBACK)

    fun isFireTv(context: Context): Boolean = context.packageManager.hasSystemFeature(FIRE_TV)

    /** Whether the device declares a microphone (TVs do not; a USB one may still be attached). */
    fun hasMicrophone(context: Context): Boolean =
        context.packageManager.hasSystemFeature(PackageManager.FEATURE_MICROPHONE)
}
