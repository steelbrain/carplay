package rs.carplay.receiver

import android.Manifest
import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.graphics.Color
import android.location.LocationManager
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.util.Log
import android.view.KeyEvent
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.core.content.edit
import androidx.core.net.toUri
import androidx.core.splashscreen.SplashScreen.Companion.installSplashScreen
import kotlinx.coroutines.delay
import org.json.JSONObject
import rs.carplay.receiver.ui.HomeNetworkDialog
import rs.carplay.receiver.ui.LogScreen
import rs.carplay.receiver.ui.ReceiverTheme
import rs.carplay.receiver.ui.ReportScreen
import androidx.compose.ui.graphics.Color as ComposeColor

/**
 * The app's screen: the home screen ([HomeView], `crates/carplay-ui`), and the app's own page
 * (Device report, with the log). Opening it starts the receiver; the first start asks for the
 * permissions once, and whatever is still missing shows on the home screen as a problem whose
 * Fix opens Android's dialog. Native Android shows only Android's own dialogs, the TV's
 * home-network dialog, the device report and the log.
 */
class MainActivity : ComponentActivity() {
    private val version: JSONObject by lazy {
        runCatching { JSONObject(Native.version()) }.getOrElse { JSONObject().put("error", it.toString()) }
    }

    private lateinit var home: HomeView

    /** `home`, `report` (Device report) or `log`. */
    private var screen by mutableStateOf("home")

    /** Back belongs to the home screen now (one of its pages is open). */
    private var homeBack by mutableStateOf(false)
    private var device by mutableStateOf<HomeModel.Device?>(null)

    /** Bumped when the stored settings change, so the model is built again. */
    private var settingsRevision by mutableIntStateOf(0)

    /** The model last sent, for Fix. */
    private var model: HomeModel? = null

    /** Fixes still to run after the current one returns (Fix walks through them all). */
    private val fixes = ArrayDeque<HomeModel.Fix>()
    private var startAfterPermissions = false
    private var pairAfterPermissions = false

    /** Bluetooth or Android's location setting turned on or off (both protected broadcasts). */
    private val switches = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) = readDevice()
    }

    private val requestPermissions = registerForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { result ->
        prefs().edit { putStringSet(ASKED, asked() + result.keys) }
        readDevice()
        if (startAfterPermissions) {
            startAfterPermissions = false
            ReceiverService.start(this)
        }
        // Android's dialog does not stop this screen (no onStart after it): the running receiver
        // takes what was allowed now (Bluetooth, the microphone's service type).
        if (AppState.status.value.run == Run.RUNNING) ReceiverService.refresh(this)
        if (pairAfterPermissions) {
            pairAfterPermissions = false
            if (missing(nearbyPermissions()).isEmpty()) makeVisible()
        }
        continueFixes()
    }

    /** Android's own screens (Bluetooth on, display over other apps, app permissions). */
    private val systemScreen = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) {
        readDevice()
        continueFixes()
    }

    /** Android's "make visible" dialog; the result is the number of seconds, or cancelled. */
    private val requestVisible = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        DeviceReport.noteDiscoverable(this, result.resultCode)
        if (result.resultCode != RESULT_CANCELED) ReceiverService.pair(this, ReceiverService.STEP_VISIBLE)
        readDevice()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        installSplashScreen()
        super.onCreate(savedInstanceState)
        // Recreated for a new system or per-app language: the app's process may hear of it after
        // this screen (App.onConfigurationChanged).
        AppLanguage.apply(this)
        savedInstanceState?.let { restore(it) }
        home = HomeView(this, ::onAction) { homeBack = it }
        setContent { Content() }
        readDevice()
        if (!prefs().getBoolean(OPENED, false)) {
            // The first start: ask for every permission once, then start.
            prefs().edit { putBoolean(OPENED, true) }
            val missing = permissions()
            if (missing.isNotEmpty()) {
                startAfterPermissions = true
                requestPermissions.launch(missing)
            }
        }
    }

    /**
     * Android's dialogs and screens outlive this activity when Android recreates it (a
     * configuration change such as the dark theme, or the app's process ended meanwhile), and
     * their results come to the new one: it must still know what to do with them, and not start
     * the receiver before the first start's permissions are answered.
     */
    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putBoolean(STATE_START_AFTER_PERMISSIONS, startAfterPermissions)
        outState.putBoolean(STATE_PAIR_AFTER_PERMISSIONS, pairAfterPermissions)
        outState.putStringArray(STATE_FIXES, fixes.map { it.name }.toTypedArray())
        outState.putString(STATE_SCREEN, screen)
    }

    private fun restore(state: Bundle) {
        startAfterPermissions = state.getBoolean(STATE_START_AFTER_PERMISSIONS)
        pairAfterPermissions = state.getBoolean(STATE_PAIR_AFTER_PERMISSIONS)
        state.getStringArray(STATE_FIXES)?.forEach { name -> HomeModel.Fix.entries.firstOrNull { it.name == name }?.let(fixes::add) }
        screen = state.getString(STATE_SCREEN) ?: screen
    }

    override fun onStart() {
        super.onStart()
        val filter = IntentFilter(BluetoothAdapter.ACTION_STATE_CHANGED).apply { addAction(LocationManager.MODE_CHANGED_ACTION) }
        ContextCompat.registerReceiver(this, switches, filter, ContextCompat.RECEIVER_EXPORTED)
        AppState.refreshPhones(ReceiverService.stateDir(this).path)
        AppState.setHeld(DialGuard.store(this).addresses)
        when (AppState.status.value.run) {
            // Started at boot from the background, the service may lack the microphone; now that a
            // screen is showing, Android lets it take it (also while it is still starting).
            Run.RUNNING, Run.STARTING -> ReceiverService.refresh(this)
            // Stopping too (the app closed and opened again at once): it starts again once stopped.
            Run.STOPPED, Run.STOPPING -> if (!startAfterPermissions) ReceiverService.start(this)
        }
        // Opened again from the launcher or Recents while the phone's picture runs: CarPlay is in
        // its own task, which the launcher does not bring back, so bring it forward.
        if (CarPlayActivity.belongsInFront(AppState.status.value)) showCarPlay()
    }

    override fun onResume() {
        super.onResume()
        readDevice()
        home.onResume()
    }

    override fun onPause() {
        home.onPause()
        super.onPause()
    }

    override fun onStop() {
        runCatching { unregisterReceiver(switches) }
        super.onStop()
    }

    /**
     * Keys for the home screen (a remote's arrows and OK, a keyboard), before Compose's focus
     * handling takes the arrows; Back goes through [BackHandler].
     */
    // Activity.dispatchKeyEvent is public Android API; androidx.core's ComponentActivity
    // marks its own override restricted, which lint reports on any override.
    @SuppressLint("RestrictedApi")
    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (screen == "home" && event.keyCode != KeyEvent.KEYCODE_BACK && home.key(event)) return true
        return super.dispatchKeyEvent(event)
    }

    @androidx.compose.runtime.Composable
    private fun Content() {
        val dark = isSystemInDarkTheme()
        LaunchedEffect(dark) { applySystemBars(dark) }
        val status by AppState.status.collectAsState()
        val pairing by AppState.pairing.collectAsState()
        val phones by AppState.phones.collectAsState()
        val held by AppState.held.collectAsState()
        val metadata by AppState.metadata.collectAsState()
        val log by AppState.log.collectAsState()
        // The pairing countdown and the Wi-Fi help step once a second.
        var tick by remember { mutableLongStateOf(0L) }
        LaunchedEffect(pairing?.open, status.phase) {
            while (pairing?.open == true || status.phase == "joining") {
                delay(1_000)
                tick++
            }
        }
        val language by AppLanguage.code.collectAsState()
        val current = device
        LaunchedEffect(status, pairing, phones, held, current, tick, settingsRevision, language) {
            if (current != null) {
                val next = buildModel(status, pairing, phones, held, current)
                model = next
                home.setModel(next.json())
            }
        }
        // Show the CarPlay screen when the phone's picture starts, unless the screen is Android's.
        // (Effects run only while this activity is started, so the change may be seen late.)
        var lastVideo by remember { mutableStateOf(status.video) }
        LaunchedEffect(status.video) {
            if (CarPlayActivity.showsWhenPictureStarts(lastVideo, status)) showCarPlay()
            lastVideo = status.video
        }
        ReceiverTheme(dark) {
            val backdrop = if (dark) BACKDROP_DARK else BACKDROP_LIGHT
            val background = if (screen == "home") {
                Modifier.background(Brush.verticalGradient(backdrop))
            } else {
                Modifier.background(MaterialTheme.colorScheme.background)
            }
            Box(Modifier.fillMaxSize().then(background).windowInsetsPadding(WindowInsets.safeDrawing)) {
                when (screen) {
                    "report" -> {
                        BackHandler { screen = "home" }
                        ReportScreen(running = status.run, version = version, onLog = { screen = "log" }, onBack = { screen = "home" })
                    }
                    "log" -> {
                        BackHandler { screen = "report" }
                        LogScreen(lines = log, metadata = metadata, onBack = { screen = "report" }, onClear = AppState::clearLog)
                    }
                    else -> {
                        BackHandler(enabled = homeBack) { home.back() }
                        AndroidView(factory = { home }, modifier = Modifier.fillMaxSize())
                    }
                }
            }
            HomeNetwork(status.askHomeNetwork)
        }
    }

    /** Home-network mode (TVs): what the iPhone did not share, asked once. */
    @androidx.compose.runtime.Composable
    private fun HomeNetwork(asked: Boolean) {
        val ask = remember(asked, settingsRevision) { if (asked) SharedNetwork.ask(this) else null } ?: return
        fun done(change: android.content.SharedPreferences.Editor.() -> Unit) {
            Settings.prefs(this).edit(commit = true) { change() }
            settingsRevision++
            AppState.update { it.copy(askHomeNetwork = false) }
            // The running receiver hands it to the iPhone now, and from now on without asking.
            val saved = Settings.load(this)
            Native.sharedSettings(saved.homeWifiName, saved.homeWifiPassphrase, saved.homeWifiPassphraseSkipped)
        }
        HomeNetworkDialog(
            ask = ask,
            onSave = { name, password ->
                done {
                    if (name.isNotBlank()) {
                        putString("homeWifiName", name.trim())
                        putBoolean("homeWifiNameFromPhone", false)
                    }
                    if (password.isNotEmpty()) {
                        putString("homeWifiPassphrase", password)
                        putBoolean("homeWifiPassphraseFromPhone", false)
                    }
                    putBoolean("homeWifiPassphraseSkipped", password.isEmpty())
                    putString("homeWifiPassphraseSsid", name.trim().ifEmpty { ask.knownName.orEmpty() })
                }
            },
            onSkip = { name ->
                done {
                    if (name.isNotBlank()) {
                        putString("homeWifiName", name.trim())
                        putBoolean("homeWifiNameFromPhone", false)
                    }
                    putBoolean("homeWifiPassphraseSkipped", true)
                    putString("homeWifiPassphraseSsid", name.trim().ifEmpty { ask.knownName.orEmpty() })
                }
            },
        )
    }

    private fun buildModel(
        status: ReceiverStatus,
        pairing: PairingStatus?,
        phones: List<KnownPhone>,
        held: Set<String>,
        device: HomeModel.Device,
    ): HomeModel {
        val settings = Settings.load(this)
        val automatic = runCatching { DisplayInfo.mode(this, settings.copy(overrideSize = false)) }.getOrNull()
            ?.takeIf { !it.has("error") }
            ?.let { HomeModel.Size(it.getInt("width"), it.getInt("height")) }
        return HomeModel.build(
            HomeModel.Inputs(
                status = status,
                pairing = pairing,
                phones = phones,
                bondedNames = bondedNames(),
                settings = settings,
                automaticSize = automatic,
                device = device,
                now = SystemClock.elapsedRealtime(),
                wifiName = status.ownNetwork,
                wifiPassphrase = status.ownPassphrase,
                heldPhones = held,
                systemLocale = AppLanguage.systemLocale,
            ),
        )
    }

    /** What the user asked for on the home screen. */
    private fun onAction(action: JSONObject) {
        when (action.optString("type")) {
            "openPairing" -> pairNew()
            "returnToCarPlay" -> showCarPlay()
            "disconnect" -> Native.disconnect()
            "forget" -> forget(action.getString("address"))
            "saveSettings" -> saveSettings(action)
            "fixProblems" -> fixProblems()
            // Stops the receiver and starts it again; unlike Quit, the app stays open (Closing).
            "restart" -> ReceiverService.stopAndStart(this)
            "quit" -> {
                // Stops the receiver until the app is opened again, also across a restart (Closing).
                ReceiverService.stop(this)
                finishAndRemoveTask()
            }
            "openPlatformSettings" -> screen = "report"
        }
    }

    /** "Pair a new iPhone": Android's dialog makes the device visible, then the window opens. */
    private fun pairNew() {
        val missing = missing(nearbyPermissions())
        if (missing.isNotEmpty()) {
            pairAfterPermissions = true
            requestPermissions.launch(missing.toTypedArray())
            return
        }
        makeVisible()
    }

    private fun makeVisible() {
        val intent = Intent(BluetoothAdapter.ACTION_REQUEST_DISCOVERABLE)
            .putExtra(BluetoothAdapter.EXTRA_DISCOVERABLE_DURATION, PhonePairing.VISIBLE_SECONDS)
        if (runCatching { requestVisible.launch(intent) }.isFailure) {
            Toast.makeText(this, Message("android.toast.not-visible").text(), Toast.LENGTH_LONG).show()
            runCatching { startActivity(Intent(android.provider.Settings.ACTION_BLUETOOTH_SETTINGS)) }
        }
    }

    /** Forget: the receiver forgets the phone and its CarPlay pairing; Android drops the bond. */
    @SuppressLint("MissingPermission") // Checked: removing the bond needs BLUETOOTH_CONNECT.
    private fun forget(address: String) {
        val stateDir = ReceiverService.stateDir(this).path
        Native.forgetPhone(stateDir, address)?.let { Log.w(TAG, "forget $address: $it") }
        // BluetoothDevice.removeBond is not public API; where Android refuses it, the bond stays
        // in Android's Bluetooth settings.
        val removed = runCatching {
            val adapter = getSystemService(BluetoothManager::class.java)?.adapter ?: return@runCatching false
            val device = adapter.getRemoteDevice(address)
            device.javaClass.getMethod("removeBond").invoke(device) as Boolean
        }.getOrElse { false }
        AppState.log("I forgot $address" + if (removed) " and removed its Bluetooth pairing" else "; Android kept its Bluetooth pairing")
        // A new pairing of the same phone may be called again.
        val guard = DialGuard(DialGuard.store(this))
        guard.clear(address)
        AppState.setHeld(guard.held)
        AppState.refreshPhones(stateDir)
    }

    private fun saveSettings(action: JSONObject) {
        val automatic = action.optBoolean("screenAutomatic", true)
        val screen = action.optJSONObject("screen")
        val name = action.optString("name").trim()
        val before = Settings.load(this)
        Settings.prefs(this).edit(commit = true) {
            Settings.putLanguage(this, action.optString("language", AppLanguage.AUTOMATIC))
            // The receiver's own Wi-Fi network follows the name (Settings.load). Empty: the
            // default, CarPlay- and the install's code.
            if (name.isEmpty()) remove("name") else putString("name", name)
            putBoolean("overrideSize", !automatic && screen != null)
            if (!automatic && screen != null) {
                putInt("overrideWidth", screen.getInt("width"))
                putInt("overrideHeight", screen.getInt("height"))
            }
        }
        settingsRevision++
        AppLanguage.apply(this)
        // A new language alone shows at once and restarts nothing, as on Linux.
        if (Settings.restarts(before, Settings.load(this)) && AppState.status.value.run != Run.STOPPED) {
            ReceiverService.restart(this)
        }
    }

    /** Fix: runs every fix the problems offer, one Android screen after another. */
    private fun fixProblems() {
        fixes.clear()
        fixes.addAll(model?.findings.orEmpty().mapNotNull { it.fix }.distinct().sorted())
        continueFixes()
    }

    private fun continueFixes() {
        val fix = fixes.removeFirstOrNull() ?: return
        when (fix) {
            HomeModel.Fix.PERMISSIONS -> {
                val missing = permissions()
                when {
                    missing.isEmpty() -> continueFixes()
                    // Refused for good: only the app's page in Android's settings can allow it now.
                    missing.any { it in asked() && !shouldShowRequestPermissionRationale(it) } -> {
                        val intent = Intent(android.provider.Settings.ACTION_APPLICATION_DETAILS_SETTINGS, "package:$packageName".toUri())
                        openSystemScreen(intent)
                    }
                    else -> requestPermissions.launch(missing)
                }
            }
            HomeModel.Fix.BLUETOOTH_ON -> openSystemScreen(Intent(BluetoothAdapter.ACTION_REQUEST_ENABLE))
            HomeModel.Fix.LOCATION_ON -> openSystemScreen(Intent(android.provider.Settings.ACTION_LOCATION_SOURCE_SETTINGS))
            HomeModel.Fix.BACKGROUND_LOCATION -> {
                val fine = Manifest.permission.ACCESS_FINE_LOCATION
                val background = Manifest.permission.ACCESS_BACKGROUND_LOCATION
                // Android 10 asks in a dialog; 11 and 12 open the app's location page.
                requestPermissions.launch(if (Build.VERSION.SDK_INT == 29) arrayOf(fine, background) else arrayOf(background))
            }
            HomeModel.Fix.OVERLAY -> {
                val forApp = Intent(android.provider.Settings.ACTION_MANAGE_OVERLAY_PERMISSION, "package:$packageName".toUri())
                if (!openSystemScreen(forApp, next = false) &&
                    !openSystemScreen(Intent(android.provider.Settings.ACTION_MANAGE_OVERLAY_PERMISSION), next = false)
                ) {
                    Toast.makeText(this, Message("android.toast.no-permission-screen").text(), Toast.LENGTH_LONG).show()
                    continueFixes()
                }
            }
            HomeModel.Fix.RESTART -> {
                ReceiverService.restart(this)
                continueFixes()
            }
        }
    }

    /** Opens one of Android's screens; false (and, with [next], on to the next fix) if there is none. */
    private fun openSystemScreen(intent: Intent, next: Boolean = true): Boolean {
        val opened = runCatching { systemScreen.launch(intent) }.isSuccess
        if (!opened && next) continueFixes()
        return opened
    }

    /** What the device allows and has now. */
    private fun readDevice() {
        val adapter = getSystemService(BluetoothManager::class.java)?.adapter
        val settings = Settings.load(this)
        val fine = granted(Manifest.permission.ACCESS_FINE_LOCATION)
        device = HomeModel.Device(
            tv = Tv.isTv(this),
            dark = Settings.dark(this),
            bluetoothPresent = adapter != null,
            bluetoothOn = runCatching { adapter?.isEnabled == true }.getOrDefault(false),
            overlayAllowed = android.provider.Settings.canDrawOverlays(this),
            developmentIdentity = version.optString("identity") == "development",
            // Only for Wi-Fi Direct; home-network mode (TVs) creates no network.
            backgroundLocationNeeded = Build.VERSION.SDK_INT <= 32 && settings.wifiMode != Settings.WIFI_SHARED && fine &&
                !granted(Manifest.permission.ACCESS_BACKGROUND_LOCATION),
            locationOff = HomeModel.locationOff(
                Build.VERSION.SDK_INT,
                settings.wifiMode,
                getSystemService(LocationManager::class.java)?.isLocationEnabled != false,
            ),
            missingNearby = missing(nearbyPermissions()),
            missingLocation = missing(locationPermissions()),
            missingNotifications = missing(notificationPermissions()),
            missingMicrophone = missing(microphonePermissions()),
        )
    }

    private fun nearbyPermissions(): List<String> = buildList {
        if (Build.VERSION.SDK_INT >= 31) {
            add(Manifest.permission.BLUETOOTH_CONNECT)
            add(Manifest.permission.BLUETOOTH_SCAN)
            add(Manifest.permission.BLUETOOTH_ADVERTISE)
        }
        if (Build.VERSION.SDK_INT >= 33) add(Manifest.permission.NEARBY_WIFI_DEVICES)
    }

    /** Location: Wi-Fi Direct on Android 10 to 12; on an Android TV, the home network's name. */
    private fun locationPermissions(): List<String> = buildList {
        if (Build.VERSION.SDK_INT < 33 && Settings.load(this@MainActivity).wifiMode != Settings.WIFI_SHARED) {
            add(Manifest.permission.ACCESS_FINE_LOCATION)
        }
        if (SharedNetwork.locationShowsName(this@MainActivity)) {
            add(Manifest.permission.ACCESS_FINE_LOCATION)
            add(Manifest.permission.ACCESS_COARSE_LOCATION)
        }
    }.distinct()

    private fun notificationPermissions(): List<String> =
        if (Build.VERSION.SDK_INT >= 33) listOf(Manifest.permission.POST_NOTIFICATIONS) else emptyList()

    private fun microphonePermissions(): List<String> =
        if (Settings.asksForMicrophone(this)) listOf(Manifest.permission.RECORD_AUDIO) else emptyList()

    /** Runtime permissions the receiver uses that are not granted; whatever is refused is reported, not required. */
    private fun permissions(): Array<String> =
        missing(nearbyPermissions() + locationPermissions() + notificationPermissions() + microphonePermissions()).toTypedArray()

    private fun missing(permissions: List<String>): List<String> = permissions.distinct().filter { !granted(it) }

    private fun granted(permission: String) = ContextCompat.checkSelfPermission(this, permission) == PackageManager.PERMISSION_GRANTED

    /** Permissions asked for before (to tell "refused for good" from "never asked"). */
    private fun asked(): Set<String> = prefs().getStringSet(ASKED, emptySet()).orEmpty()

    private fun prefs() = getSharedPreferences(PREFS, MODE_PRIVATE)

    @SuppressLint("MissingPermission") // Names only with BLUETOOTH_CONNECT; refused, they are left out.
    private fun bondedNames(): Map<String, String> = runCatching {
        getSystemService(BluetoothManager::class.java)?.adapter?.bondedDevices.orEmpty()
            .mapNotNull { d -> d.name?.let { d.address.uppercase() to it } }.toMap()
    }.getOrDefault(emptyMap())

    /** Light or dark status and navigation bar icons to match the appearance. */
    private fun applySystemBars(dark: Boolean) {
        val style = if (dark) {
            SystemBarStyle.dark(Color.TRANSPARENT)
        } else {
            SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT)
        }
        enableEdgeToEdge(statusBarStyle = style, navigationBarStyle = style)
    }

    private fun showCarPlay() {
        home.reset()
        val intent = Intent(this, CarPlayActivity::class.java)
        if (AppState.status.value.hostScreen) intent.action = CarPlayActivity.ACTION_RETURN
        startActivity(intent)
    }

    companion object {
        private const val TAG = "carplay-main"
        private const val PREFS = "app"

        /** The app has been opened (the first start asked for the permissions). */
        const val OPENED = "opened"
        private const val ASKED = "askedPermissions"

        /** Saved instance state ([onSaveInstanceState]). */
        private const val STATE_START_AFTER_PERMISSIONS = "startAfterPermissions"
        private const val STATE_PAIR_AFTER_PERMISSIONS = "pairAfterPermissions"
        private const val STATE_FIXES = "fixes"
        private const val STATE_SCREEN = "screen"

        /** The edges of the home screen's backdrop (docs/design/ui.md 1.2), behind the system bars. */
        private val BACKDROP_DARK = listOf(ComposeColor(0xFF070C18), ComposeColor(0xFF070A12))
        private val BACKDROP_LIGHT = listOf(ComposeColor(0xFFBFD4EA), ComposeColor(0xFFD5DBE2))

        /** Whether the app has been opened once (BOOT_COMPLETED starts the receiver only then). */
        fun opened(context: Context): Boolean =
            context.getSharedPreferences(PREFS, MODE_PRIVATE).getBoolean(OPENED, false) ||
                Settings.prefs(context).getBoolean("welcomed", false)
    }
}
