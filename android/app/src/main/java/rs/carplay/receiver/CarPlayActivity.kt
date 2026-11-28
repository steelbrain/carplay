package rs.carplay.receiver

import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.os.Bundle
import android.util.Log
import android.util.TypedValue
import android.view.Gravity
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.TextView
import androidx.activity.BackEventCompat
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch

/**
 * The CarPlay screen: the phone's video on a full-screen surface (letterboxed to the CarPlay
 * screen's aspect ratio), touches and keys back to the phone. D-pad, select, Back, Menu and
 * channel keys play CarPlay's knob (each key-down and key-up goes to Rust, which times them):
 * Back is CarPlay's back, and Back held for 0.8 s shows the receiver's own screen.
 */
class CarPlayActivity : ComponentActivity() {
    private lateinit var surface: SurfaceView
    private lateinit var frame: AspectFrame
    private lateinit var message: TextView

    /** Pointer IDs in finger slots 0 and 1 (-1: free). */
    private val slots = intArrayOf(-1, -1)

    /** Key codes whose key-down went to the knob, so their key-up does too. */
    private val knobKeys = mutableSetOf<Int>()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        WindowCompat.setDecorFitsSystemWindows(window, false)
        WindowInsetsControllerCompat(window, window.decorView).apply {
            hide(WindowInsetsCompat.Type.systemBars())
            systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        }

        surface = SurfaceView(this)
        frame = AspectFrame(this).apply { addView(surface) }
        message = TextView(this).apply {
            setTextColor(Color.rgb(0xB0, 0xB0, 0xB0))
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 18f)
            gravity = Gravity.START
            setPadding(48, 48, 48, 48)
        }
        val root = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            addView(frame, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
            addView(message, FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP or Gravity.START))
        }
        setContentView(root)

        surface.holder.addCallback(object : SurfaceHolder.Callback {
            override fun surfaceCreated(holder: SurfaceHolder) = Video.setSurface(holder.surface)

            override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) =
                Video.setSurface(holder.surface)

            override fun surfaceDestroyed(holder: SurfaceHolder) = Video.setSurface(null)
        })
        surface.setOnTouchListener { v, event -> touch(v, event) }
        onBackPressedDispatcher.addCallback(this, backToKnob)

        lifecycleScope.launch {
            // Once a phone was connected, its leaving closes this screen: Android shows what was
            // there before, the launcher when CarPlay came up by itself, else the app's home.
            var connected = false
            // The message follows the app's language too (a new one saved on the home screen).
            AppState.status.combine(AppLanguage.code) { status, _ -> status }.collect { status ->
                val now = status.run == Run.RUNNING && status.phase == "connected"
                if (now != connected) Log.i(TAG, "phone ${if (now) "connected" else "gone (${status.run}, ${status.phase})"}")
                if (connected && !now) {
                    finish()
                    return@collect
                }
                connected = now
                frame.setAspect(Video.width, Video.height)
                message.text = when {
                    status.run == Run.STOPPED -> Message("status.not-running").text()
                    !status.video -> ReceiverService.statusText(status, AppState.metadata.value, Tv.isTv(this@CarPlayActivity))
                        .let { "${it.first}\n${it.second}" }
                    else -> ""
                }
                message.visibility = if (message.text.isEmpty()) View.GONE else View.VISIBLE
                // Without video the last picture would stay on the surface: hide it (this releases
                // the surface; the decoder gets a new one and asks for a key frame when video returns).
                surface.visibility = if (status.video) View.VISIBLE else View.INVISIBLE
            }
        }
    }

    override fun onStart() {
        super.onStart()
        when (AppState.status.value.run) {
            // Opened by itself after a start at boot: now Android lets the service take the
            // microphone (also while it is still starting).
            Run.RUNNING, Run.STARTING -> ReceiverService.refresh(this)
            // Opened from Recents after the app's process ended (or after a stop): like the home
            // screen, a screen of the app starts the receiver, so CarPlay comes back with the phone.
            Run.STOPPED, Run.STOPPING -> ReceiverService.start(this)
        }
    }

    override fun onResume() {
        super.onResume()
        // Coming back from the launcher (recents, the notification, Back to CarPlay: ACTION_RETURN,
        // which resumes this screen too): CarPlay takes the screen again.
        if (AppState.status.value.hostScreen) Native.returnToCarPlay()
    }

    /**
     * Back as the knob's back. Android 16 hands an app that targets it the Back key only here
     * (key-down as [handleOnBackStarted], key-up as [handleOnBackPressed]); older versions
     * deliver it to [onKeyDown] and [onKeyUp], and come here for the back gesture only.
     */
    private val backToKnob = object : OnBackPressedCallback(true) {
        private var down = false

        override fun handleOnBackStarted(backEvent: BackEventCompat) {
            down = AppState.status.value.video
            if (down) backDown()
        }

        override fun handleOnBackPressed() {
            when {
                down -> backUp(release = true)
                AppState.status.value.video -> {
                    Native.knob(Native.KNOB_BACK, true)
                    Native.knob(Native.KNOB_BACK, false)
                }
                // Nothing from the phone on screen: leave.
                else -> finish()
            }
            down = false
        }

        override fun handleOnBackCancelled() {
            if (down) backUp(release = false)
            down = false
        }
    }

    private fun backDown() {
        backHeld = true
        Native.knob(Native.KNOB_BACK, true)
    }

    /**
     * Back let go (`release`) or cancelled. A Back held long enough has already given the screen
     * to the receiver (Rust's `hostScreen` event); its screen opens now, so the release does not
     * land in it as a Back of its own.
     */
    private fun backUp(release: Boolean) {
        backHeld = false
        if (release) Native.knob(Native.KNOB_BACK, false) else Native.knobRelease()
        if (AppState.status.value.hostScreen) showReceiver(this)
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean {
        val knob = knobKey(keyCode)
        if (knob != 0) {
            // Without the phone's picture the keys do what they do in Android (Back leaves).
            if (!AppState.status.value.video) return super.onKeyDown(keyCode, event)
            // Held keys repeat on the knob's own timing.
            if (event.repeatCount == 0 && knobKeys.add(keyCode)) {
                if (knob == Native.KNOB_BACK) backDown() else Native.knob(knob, true)
            }
            return true
        }
        val code = when (keyCode) {
            KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE, KeyEvent.KEYCODE_MEDIA_PLAY, KeyEvent.KEYCODE_MEDIA_PAUSE,
            KeyEvent.KEYCODE_HEADSETHOOK,
            -> Native.KEY_PLAY_PAUSE
            KeyEvent.KEYCODE_MEDIA_NEXT, KeyEvent.KEYCODE_MEDIA_FAST_FORWARD -> Native.KEY_NEXT
            KeyEvent.KEYCODE_MEDIA_PREVIOUS, KeyEvent.KEYCODE_MEDIA_REWIND -> Native.KEY_PREVIOUS
            KeyEvent.KEYCODE_SEARCH -> Native.KEY_SIRI
            else -> return super.onKeyDown(keyCode, event)
        }
        if (event.repeatCount == 0) Native.key(code)
        return true
    }

    override fun onKeyUp(keyCode: Int, event: KeyEvent): Boolean {
        if (knobKeys.remove(keyCode)) {
            val knob = knobKey(keyCode)
            when {
                knob == Native.KNOB_BACK -> backUp(release = !event.isCanceled)
                event.isCanceled -> Native.knobRelease()
                else -> Native.knob(knob, false)
            }
            return true
        }
        return super.onKeyUp(keyCode, event)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        // A dialog or another window took the keys: their key-ups will not come here.
        if (!hasFocus && knobKeys.isNotEmpty()) {
            knobKeys.clear()
            backHeld = false
            Native.knobRelease()
        }
    }

    private fun touch(view: View, event: MotionEvent): Boolean {
        val w = view.width
        val h = view.height
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                val index = event.actionIndex
                val slot = slots.indexOf(-1)
                if (slot >= 0) {
                    slots[slot] = event.getPointerId(index)
                    Native.touch(slot, true, event.getX(index), event.getY(index), w, h)
                }
            }
            MotionEvent.ACTION_MOVE -> {
                for (i in 0 until event.pointerCount) {
                    val slot = slots.indexOf(event.getPointerId(i))
                    if (slot >= 0) Native.touch(slot, true, event.getX(i), event.getY(i), w, h)
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP -> {
                val index = event.actionIndex
                val slot = slots.indexOf(event.getPointerId(index))
                if (slot >= 0) {
                    Native.touch(slot, false, event.getX(index), event.getY(index), w, h)
                    slots[slot] = -1
                }
            }
            MotionEvent.ACTION_CANCEL -> {
                for (slot in slots.indices) {
                    if (slots[slot] >= 0) {
                        val i = event.findPointerIndex(slots[slot])
                        val (x, y) = if (i >= 0) event.getX(i) to event.getY(i) else 0f to 0f
                        Native.touch(slot, false, x, y, w, h)
                        slots[slot] = -1
                    }
                }
            }
        }
        if (event.actionMasked == MotionEvent.ACTION_UP) view.performClick()
        return true
    }

    companion object {
        /**
         * The knob key for an Android key code, or 0: the keys a TV remote, game pad or keyboard
         * delivers to apps. Home and the assistant key never reach
         * an app; Menu stands in for CarPlay's home.
         */
        fun knobKey(keyCode: Int): Int = when (keyCode) {
            KeyEvent.KEYCODE_DPAD_UP -> Native.KNOB_UP
            KeyEvent.KEYCODE_DPAD_DOWN -> Native.KNOB_DOWN
            KeyEvent.KEYCODE_DPAD_LEFT -> Native.KNOB_LEFT
            KeyEvent.KEYCODE_DPAD_RIGHT -> Native.KNOB_RIGHT
            KeyEvent.KEYCODE_CHANNEL_DOWN, KeyEvent.KEYCODE_PAGE_UP -> Native.KNOB_ROTATE_LEFT
            KeyEvent.KEYCODE_CHANNEL_UP, KeyEvent.KEYCODE_PAGE_DOWN -> Native.KNOB_ROTATE_RIGHT
            KeyEvent.KEYCODE_DPAD_CENTER, KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER,
            KeyEvent.KEYCODE_BUTTON_A,
            -> Native.KNOB_SELECT
            KeyEvent.KEYCODE_BACK, KeyEvent.KEYCODE_BUTTON_B, KeyEvent.KEYCODE_ESCAPE -> Native.KNOB_BACK
            KeyEvent.KEYCODE_MENU, KeyEvent.KEYCODE_MOVE_HOME -> Native.KNOB_HOME
            else -> 0
        }

        /**
         * Whether the CarPlay screen belongs in front of the app's own: the phone's picture runs
         * and the screen has not been given to Android (the dock's host-app icon, or Back held,
         * which opens the receiver's screen on purpose).
         */
        fun belongsInFront(status: ReceiverStatus): Boolean =
            status.run == Run.RUNNING && status.phase == "connected" && status.video && !status.hostScreen

        /**
         * Whether the home screen brings CarPlay up because the phone's picture just started
         * ([wasVideo] false, now true). Not while the screen is Android's: the phone may set its
         * picture up again on its own, and only the user takes the screen back from Android
         * (Back to CarPlay, the notification, or CarPlay's card in Recents).
         */
        fun showsWhenPictureStarts(wasVideo: Boolean, status: ReceiverStatus): Boolean =
            !wasVideo && belongsInFront(status)

        /** Back is down on the CarPlay screen (the receiver's screen waits for its release). */
        @Volatile var backHeld = false
            private set

        /** The receiver's own screen, after Back was held on the CarPlay screen. */
        fun showReceiver(context: Context) {
            val intent = Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            runCatching { context.startActivity(intent) }.onFailure { Log.w(TAG, "cannot show the receiver's screen", it) }
        }

        const val ACTION_RETURN = "rs.carplay.receiver.action.RETURN"
        const val ACTION_SHOW = "rs.carplay.receiver.action.SHOW"
        private const val TAG = "carplay-screen"
    }
}

/** Lays its one child out centred at the largest size with a given aspect ratio. */
class AspectFrame(context: Context) : ViewGroup(context) {
    private var aspectWidth = 0
    private var aspectHeight = 0

    fun setAspect(width: Int, height: Int) {
        if (width != aspectWidth || height != aspectHeight) {
            aspectWidth = width
            aspectHeight = height
            requestLayout()
        }
    }

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        val w = MeasureSpec.getSize(widthMeasureSpec)
        val h = MeasureSpec.getSize(heightMeasureSpec)
        setMeasuredDimension(w, h)
        val (cw, ch) = fit(w, h)
        getChildAt(0)?.measure(MeasureSpec.makeMeasureSpec(cw, MeasureSpec.EXACTLY), MeasureSpec.makeMeasureSpec(ch, MeasureSpec.EXACTLY))
    }

    override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) {
        val w = r - l
        val h = b - t
        val (cw, ch) = fit(w, h)
        val x = (w - cw) / 2
        val y = (h - ch) / 2
        getChildAt(0)?.layout(x, y, x + cw, y + ch)
    }

    private fun fit(w: Int, h: Int): Pair<Int, Int> {
        if (aspectWidth <= 0 || aspectHeight <= 0 || w <= 0 || h <= 0) return w to h
        val scale = minOf(w.toDouble() / aspectWidth, h.toDouble() / aspectHeight)
        return (aspectWidth * scale).toInt().coerceAtMost(w) to (aspectHeight * scale).toInt().coerceAtMost(h)
    }
}
