package rs.carplay.receiver

/**
 * The Rust library (`crates/carplay-android`): the CarPlay protocol. Every function is safe to
 * call when the receiver is not running (inputs are then dropped).
 */
object Native {
    init {
        System.loadLibrary("carplay_android")
    }

    /** `{"version", "identity": "development"|"supplied", "identityDescription", "commonName"}`. */
    @JvmStatic external fun version(): String

    /** Starts the receiver with a configuration (see `config.rs`). Returns null or an error. */
    @JvmStatic external fun start(config: String, stateDir: String, callbacks: NativeCallbacks): String?

    /** Stops the receiver; waits up to a few seconds for the session to close. */
    @JvmStatic external fun stop()

    @JvmStatic external fun bluetoothOpened(conn: Long, address: String)

    @JvmStatic external fun bluetoothData(conn: Long, data: ByteArray, length: Int)

    @JvmStatic external fun bluetoothClosed(conn: Long)

    /** An iPhone's `_carplay-ctrl._tcp` addresses, one `ip:port` or `[ip%scope]:port` per line. */
    @JvmStatic external fun phoneFound(addresses: String)

    @JvmStatic external fun touch(finger: Int, down: Boolean, x: Float, y: Float, viewWidth: Int, viewHeight: Int)

    /** A key pressed and released at once: [KEY_SIRI], [KEY_PLAY_PAUSE], [KEY_NEXT], [KEY_PREVIOUS]. */
    @JvmStatic external fun key(code: Int)

    /**
     * A key that plays the CarPlay knob went down or up ([KNOB_UP] ... [KNOB_HOME]); Rust times
     * tilts, repeats and the held Back (`carplay_airplay::knob`).
     */
    @JvmStatic external fun knob(code: Int, down: Boolean)

    /** The CarPlay screen lost the keys: let go of held knob keys. */
    @JvmStatic external fun knobRelease()

    /**
     * Which network to hand the iPhone in shared-network mode, from what the app sees of the
     * network it is on (see `shared.rs`): `{"askPhone", "ssid", "passphrase", "channel",
     * "security", "ssidFrom", "passphraseFrom", "addresses"}` (with `askPhone` the iPhone is
     * asked for what is missing, and `ssid` may be empty) or `{"error"}`.
     */
    @JvmStatic external fun sharedNetwork(request: String): String

    /**
     * Home-network mode, receiver running: the user typed the network's name or password, or
     * chose to go on without the password, after the iPhone did not share them.
     */
    @JvmStatic external fun sharedSettings(ssid: String, passphrase: String, skipped: Boolean)

    /** One 20 ms microphone packet for a stream: 16-bit little-endian PCM, or one Opus packet, as its `micOpen` asked. */
    @JvmStatic external fun microphone(stream: Long, pcm: ByteArray, length: Int)

    @JvmStatic external fun returnToCarPlay()

    @JvmStatic external fun requestKeyFrame()

    @JvmStatic external fun setNightMode(night: Boolean)

    /**
     * Forgets one iPhone: its entry and its CarPlay pairing, ending its session first when it is
     * the connected one. Returns null or an error. (The app removes the Bluetooth bond.)
     */
    @JvmStatic external fun forgetPhone(stateDir: String, address: String): String?

    /** Ends the CarPlay session; the receiver leaves the phone alone for two minutes. */
    @JvmStatic external fun disconnect()

    /**
     * The pairing window ([PhonePairing]) opened or closed: an iPhone with no CarPlay pairing may
     * pair over Wi-Fi only while it is open, and for a minute after.
     */
    @JvmStatic external fun pairingWindow(open: Boolean)

    /** `{"paired": N, "phones": [{"bluetoothAddress", "name", "carplayKey"}]}`, most recent first. */
    @JvmStatic external fun knownPhones(stateDir: String): String

    /**
     * The locale Automatic stands for (a BCP 47 tag, or null) and the Language setting
     * ([Settings.language]); Rust keeps the language they resolve to for [text]. Returns its
     * code (`en`, `zh-Hans`, `fr`, ...). See [AppLanguage].
     */
    @JvmStatic external fun setLanguage(systemLocale: String?, setting: String?): String

    /**
     * The catalog message [key] (`crates/carplay-ui/locales/en.toml`) in the app's language, with
     * its placeholders' values from [args], a JSON object or null; empty for a key the catalog
     * lacks. See [Message].
     */
    @JvmStatic external fun text(key: String, args: String?): String

    /** The home screen's model ([HomeModel.json]). Returns null or why it was refused. */
    @JvmStatic external fun homeModel(json: String): String?

    /** [HomeView]'s GL thread: a new GL context. Returns null or why the screen cannot be painted. */
    @JvmStatic external fun homeSurfaceCreated(): String?

    /** [HomeView]'s GL thread: the surface's size in pixels. */
    @JvmStatic external fun homeSurfaceChanged(width: Int, height: Int)

    /** [HomeView]'s GL thread: draws a frame; `{"actions": [...], "repaintMs", "back"}`. */
    @JvmStatic external fun homeDraw(): String

    /** The first finger on the home screen: down 0, up 1, move 2, cancel 3; surface pixels. */
    @JvmStatic external fun homeTouch(action: Int, x: Float, y: Float)

    /** A key on the home screen; returns whether the screen uses it. */
    @JvmStatic external fun homeKey(code: Int, down: Boolean, repeat: Boolean, unicode: Int, shift: Boolean): Boolean

    /** The home screen goes back to its main page (CarPlay took the screen). */
    @JvmStatic external fun homeReset()

    /** Whether a physical keyboard is attached (text fields then take typing directly). */
    @JvmStatic external fun homePhysicalKeyboard(present: Boolean)

    /** The CarPlay screen for a display description: `{"width", "height", "widthMm", "heightMm"}` or `{"error"}`. */
    @JvmStatic external fun displayMode(display: String): String

    /**
     * Starts the adaptive playout of an audio stream (`playout.rs`) with the cushion range and
     * RTP clock from `onAudioOpen`. Returns a handle for the other playout calls.
     */
    @JvmStatic external fun playoutOpen(stream: Long, audioType: String, cushionMinMs: Int, cushionMaxMs: Int, clockRate: Int): Long

    /** The stream's `AudioTrack` was (re)opened; its playback head moves in steps of about [periodUs]. */
    @JvmStatic external fun playoutDevice(handle: Long, periodUs: Long)

    /** Whether a packet with this RTP timestamp is still wanted; false: skip it without decoding. */
    @JvmStatic external fun playoutAdmit(handle: Long, timestamp: Int): Boolean

    /**
     * What to do with a decoded packet (16-bit little-endian PCM) with [queuedUs] still in the
     * `AudioTrack`: -1 drop it, 0 write it, or the microseconds of silence to write before it.
     */
    @JvmStatic external fun playoutPacket(
        handle: Long,
        timestamp: Int,
        queuedUs: Long,
        pcm: ByteArray,
        length: Int,
        channels: Int,
        rate: Int,
    ): Long

    /** The stream ended; Rust logs its cushion, jitter, underruns and drops. */
    @JvmStatic external fun playoutClose(handle: Long)

    const val KEY_SIRI = 3
    const val KEY_PLAY_PAUSE = 4
    const val KEY_NEXT = 5
    const val KEY_PREVIOUS = 6

    const val KNOB_UP = 1
    const val KNOB_DOWN = 2
    const val KNOB_LEFT = 3
    const val KNOB_RIGHT = 4
    const val KNOB_ROTATE_LEFT = 5
    const val KNOB_ROTATE_RIGHT = 6
    const val KNOB_SELECT = 7
    const val KNOB_BACK = 8
    const val KNOB_HOME = 9
}

/** What the receiver asks of the app. Called on the receiver's threads, never the main thread. */
interface NativeCallbacks {
    /** A control event as JSON; `type` tells them apart (see `output.rs`). */
    fun onEvent(json: String)

    /** A log line with an `android.util.Log` priority. */
    fun onLog(priority: Int, message: String)

    /** Configure the video decoder: `video/avc` (csd-0 SPS, csd-1 PPS) or `video/hevc` (csd-0). */
    fun onVideoConfig(mime: String, csd0: ByteArray, csd1: ByteArray?, width: Int, height: Int)

    /** An Annex-B access unit. */
    fun onVideoFrame(data: ByteArray, ptsUs: Long)

    /** Open an audio stream: `audio/raw` (16-bit LE PCM), `audio/mp4a-latm` or `audio/opus`. */
    fun onAudioOpen(
        stream: Long,
        mime: String,
        sampleRate: Int,
        channels: Int,
        csd0: ByteArray?,
        csd1: ByteArray?,
        csd2: ByteArray?,
        audioType: String,
        streamType: Int,
        duckable: Boolean,
        clockRate: Int,
        cushionMinMs: Int,
        cushionMaxMs: Int,
    )

    /** A packet for an open stream with its RTP timestamp (an unsigned 32-bit value). */
    fun onAudio(stream: Long, data: ByteArray, timestamp: Int)

    fun onBluetoothWrite(conn: Long, data: ByteArray)

    /** Album artwork (JPEG or PNG) for what is playing, or null when it went away. */
    fun onArtwork(data: ByteArray?)
}
