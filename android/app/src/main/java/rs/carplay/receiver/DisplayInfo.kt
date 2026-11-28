package rs.carplay.receiver

import android.content.Context
import android.os.Build
import android.util.DisplayMetrics
import android.view.WindowManager
import org.json.JSONObject

/**
 * The screen the app runs on, as Rust's `display` configuration: the full window in pixels and
 * the panel's density (Rust works out the picture size, at most 1920 x 1080, and the physical
 * size from them), the frame rate the screen supports, and the picture size the user chose, if
 * any.
 */
object DisplayInfo {
    fun json(context: Context, settings: Settings): JSONObject {
        val wm = context.getSystemService(WindowManager::class.java)
        val (width, height) = if (Build.VERSION.SDK_INT >= 30) {
            val bounds = wm.maximumWindowMetrics.bounds
            bounds.width() to bounds.height()
        } else {
            val metrics = DisplayMetrics()
            @Suppress("DEPRECATION")
            wm.defaultDisplay.getRealMetrics(metrics)
            metrics.widthPixels to metrics.heightPixels
        }
        val metrics = context.resources.displayMetrics
        return JSONObject().apply {
            put("widthPixels", width)
            put("heightPixels", height)
            put("xdpi", metrics.xdpi.toDouble())
            put("ydpi", metrics.ydpi.toDouble())
            put("fps", Settings.fps(context))
            if (settings.overrideSize) {
                put("overrideWidth", settings.overrideWidth)
                put("overrideHeight", settings.overrideHeight)
            }
        }
    }

    /** What Rust makes of it: `{"width", "height", "widthMm", "heightMm"}` or `{"error"}`. */
    fun mode(context: Context, settings: Settings): JSONObject =
        JSONObject(Native.displayMode(json(context, settings).toString()))
}
