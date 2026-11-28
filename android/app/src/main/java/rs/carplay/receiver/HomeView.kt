package rs.carplay.receiver

import android.annotation.SuppressLint
import android.content.Context
import android.content.res.Configuration
import android.opengl.GLSurfaceView
import android.util.Log
import android.view.KeyEvent
import android.view.MotionEvent
import org.json.JSONObject
import javax.microedition.khronos.egl.EGLConfig
import javax.microedition.khronos.opengles.GL10

/**
 * The home screen: `crates/carplay-ui` (the same screens as the Linux receiver) painted by Rust
 * with OpenGL ES on this view's GL thread (`crates/carplay-android/src/home.rs`). The app sends
 * the model ([HomeModel]) and the first finger and keys; each frame comes back with what the user
 * asked for, which [onAction] gets on the main thread. Frames are drawn only on input, a new
 * model, or when egui asks for one.
 */
@SuppressLint("ViewConstructor")
class HomeView(
    context: Context,
    /** An action (`home.rs` `ActionJson`), on the main thread. */
    private val onAction: (JSONObject) -> Unit,
    /** Whether Back belongs to the screen now (another page is open), on the main thread. */
    private val onBack: (Boolean) -> Unit,
) : GLSurfaceView(context) {
    private val redraw = Runnable { requestRender() }

    init {
        setEGLContextClientVersion(2)
        preserveEGLContextOnPause = true
        setRenderer(object : Renderer {
            override fun onSurfaceCreated(gl: GL10?, config: EGLConfig?) {
                Native.homeSurfaceCreated()?.let { Log.e(TAG, "home screen: $it") }
            }

            override fun onSurfaceChanged(gl: GL10?, width: Int, height: Int) {
                Native.homeSurfaceChanged(width, height)
            }

            override fun onDrawFrame(gl: GL10?) {
                val frame = runCatching { JSONObject(Native.homeDraw()) }.getOrNull() ?: return
                val actions = frame.optJSONArray("actions")
                val back = frame.optBoolean("back")
                val repaint = if (frame.isNull("repaintMs")) -1L else frame.optLong("repaintMs", -1)
                post {
                    onBack(back)
                    if (actions != null) for (i in 0 until actions.length()) onAction(actions.getJSONObject(i))
                    removeCallbacks(redraw)
                    if (repaint >= 0) postDelayed(redraw, repaint.coerceAtLeast(MIN_FRAME_MS))
                }
            }
        })
        renderMode = RENDERMODE_WHEN_DIRTY
        isFocusable = true
        isFocusableInTouchMode = true
        // The screen draws its own focus ring; Android's grey highlight would cover all of it.
        defaultFocusHighlightEnabled = false
        Native.homePhysicalKeyboard(resources.configuration.keyboard == Configuration.KEYBOARD_QWERTY)
    }

    /** A new model (JSON); drawn at once. */
    fun setModel(json: String) {
        Native.homeModel(json)?.let { Log.e(TAG, it) }
        requestRender()
    }

    /** Back to the main page (CarPlay took the screen). */
    fun reset() {
        Native.homeReset()
        requestRender()
    }

    /** A key for the screen; false if it has no use for it. */
    fun key(event: KeyEvent): Boolean {
        val down = when (event.action) {
            KeyEvent.ACTION_DOWN -> true
            KeyEvent.ACTION_UP -> false
            else -> return false
        }
        val used = Native.homeKey(event.keyCode, down, event.repeatCount > 0, event.unicodeChar, event.isShiftPressed)
        if (used) requestRender()
        return used
    }

    /** Back, pressed and let go (from the activity's back handling). */
    fun back() {
        Native.homeKey(KeyEvent.KEYCODE_BACK, true, false, 0, false)
        Native.homeKey(KeyEvent.KEYCODE_BACK, false, false, 0, false)
        requestRender()
    }

    private val finger = FirstFinger()

    @SuppressLint("ClickableViewAccessibility") // The screen is painted by Rust; touches go there.
    override fun onTouchEvent(event: MotionEvent): Boolean {
        // The first finger only; others are ignored.
        val (action, index) = finger.next(event.actionMasked, event.actionIndex, event::getPointerId, event::findPointerIndex)
            ?: return true
        Native.homeTouch(action, event.getX(index), event.getY(index))
        requestRender()
        return true
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        Native.homePhysicalKeyboard(newConfig.keyboard == Configuration.KEYBOARD_QWERTY)
    }

    private companion object {
        const val TAG = "carplay-home"

        /** At most about 60 frames a second when egui asks for more. */
        const val MIN_FRAME_MS = 16L
    }
}

/**
 * The finger that starts a gesture on the home screen, followed until it lifts. Other fingers
 * are ignored, and so is the rest of the gesture once that finger has lifted: index 0 of a
 * `MotionEvent` becomes another finger then, which Rust would take for the first one moving.
 */
class FirstFinger {
    private var id = NONE

    /**
     * What Rust gets for a touch event: the action (0 down, 1 up, 2 move, 3 cancel, as
     * `home.rs` reads them) and the first finger's index in the event, or null for nothing.
     * [idAt] and [indexOf] are the event's `getPointerId` and `findPointerIndex`.
     */
    fun next(actionMasked: Int, actionIndex: Int, idAt: (Int) -> Int, indexOf: (Int) -> Int): Pair<Int, Int>? {
        val action = when (actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                id = idAt(0)
                return 0 to 0
            }
            MotionEvent.ACTION_MOVE -> 2
            MotionEvent.ACTION_POINTER_UP -> if (idAt(actionIndex) == id) 1 else return null
            MotionEvent.ACTION_UP -> 1
            MotionEvent.ACTION_CANCEL -> 3
            else -> return null
        }
        if (id == NONE) return null
        val index = indexOf(id)
        if (action == 1 || action == 3) id = NONE
        return if (index < 0) null else action to index
    }

    private companion object {
        const val NONE = -1
    }
}
