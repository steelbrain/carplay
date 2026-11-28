package rs.carplay.receiver

import android.Manifest
import android.annotation.SuppressLint
import android.app.ActivityManager
import android.app.Notification
import android.app.PendingIntent
import android.app.Service
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothDevice
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.content.res.Configuration
import android.graphics.BitmapFactory
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import androidx.core.content.IntentCompat
import androidx.core.content.edit
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.concurrent.Executors

/**
 * The receiver at run time. Brings up the Wi-Fi Direct group and the Bluetooth RFCOMM service,
 * starts Rust with the result, and carries out what Rust asks for (Bluetooth writes, Bonjour,
 * video, audio, microphone, leaving for the launcher when the user opens the host app).
 */
class ReceiverService : Service(), NativeCallbacks {
    private val worker = Executors.newSingleThreadExecutor()
    private var wifi: WifiHost? = null
    private var network: WifiNetwork? = null
    @Volatile private var bluetooth: BluetoothLink? = null
    private var bonjour: Bonjour? = null
    private var settings: Settings? = null
    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private var pairingReceiver: BroadcastReceiver? = null
    private var addressReceiver: BroadcastReceiver? = null
    private var bluetoothStateReceiver: BroadcastReceiver? = null
    private var pairing: PhonePairing? = null
    private val dialGuard by lazy { DialGuard(DialGuard.store(this)) }

    /** Phones pairing with this device now, and the last pairing that failed (see [Bonding]). */
    private val bonding = Bonding()
    private fun pairingUnderWay() = bonding.busy(SystemClock.elapsedRealtime())

    /** Open the pairing window once the receiver runs (the user asked to pair while it was stopped). */
    @Volatile private var pairAfterStart = false
    @Volatile private var nativeRunning = false

    /**
     * Held while a start decides from the receiver's state and while [shutdown] publishes its
     * end, so a start asked for while the receiver stops is neither lost nor stopped under.
     */
    private val runLock = Any()

    /** A start was asked for while the receiver was stopping: [shutdown] starts it again (runLock). */
    private var startAfterStop = false

    /** The latest command's start ID: stopping with it leaves a service asked to start since. */
    @Volatile private var lastStartId = 0

    /** The Wi-Fi network failed while no screen of the app was showing (see [restart]). */
    @Volatile private var wifiRefusedInBackground = false

    /** Tries left for the Wi-Fi network after a start at boot (see [retryWifiAfterBoot]). */
    @Volatile private var bootRetries = 0

    /** Tries so far to listen again after Bluetooth came back (on the worker). */
    private var bluetoothRetries = 0

    /** Android's dark theme as CarPlay was last told (its night mode follows it). */
    @Volatile private var night: Boolean? = null
    private val handler = Handler(Looper.getMainLooper())

    override fun onBind(intent: Intent?): IBinder? = null

    /** The device is a TV: the notification names it so. */
    private val tv by lazy { Tv.isTv(this) }

    /** Follows the app's language while the service lives. */
    private val scope = MainScope()

    override fun onCreate() {
        super.onCreate()
        // A new language (the setting saved, or Android's changed): the notification says it in
        // that one. Android recreates the app's screens for a new system language, not services.
        scope.launch { AppLanguage.code.drop(1).collect { refreshNotification() } }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        lastStartId = startId
        // Android ended the app's process while the service ran, and starts it again (sticky).
        if (intent == null) {
            revive()
            return START_STICKY
        }
        when (intent.action) {
            // Quit, or Stop in the notification: the user closed the app (see Closing).
            ACTION_STOP -> stopByUser("stopped by the user")
            ACTION_PAIR -> pairingStep(intent)
            // Settings were saved: start again with them. A start under way may have read them
            // before they changed; this waits for it (the worker runs one task at a time).
            ACTION_RESTART -> if (nativeRunning || AppState.status.value.run == Run.STARTING) {
                enterForeground()
                worker.execute {
                    // Stopped meanwhile (that start failed, or the user stopped it): the next
                    // start reads the saved settings.
                    if (!nativeRunning) return@execute
                    Log.i(TAG, "settings saved; starting again with them")
                    AppState.update { ReceiverStatus(run = Run.STARTING) }
                    teardown()
                    startup()
                }
            } else {
                startReceiver(atBoot = false)
            }
            // Restart in Settings: stops, then starts once stopped, as a start that came while it
            // stopped does (shutdown). Unlike Stop, the app stays open (see Closing). After a start
            // under way, like ACTION_RESTART; stopped meanwhile (that start failed), it stays so.
            ACTION_STOP_AND_START -> if (nativeRunning || AppState.status.value.run == Run.STARTING) {
                enterForeground()
                worker.execute {
                    if (!nativeRunning) return@execute
                    note("Restart pressed; stopping the receiver to start it again")
                    // A start from a screen of the app, asked for as it stops (startReceiver).
                    synchronized(runLock) {
                        Revival.started(this, byUser = true)
                        startAfterStop = true
                    }
                    // The notification says "Stopping" until shutdown starts it again ("Starting").
                    AppState.update { it.copy(run = Run.STOPPING) }
                    refreshNotification()
                    shutdown()
                }
            } else {
                startReceiver(atBoot = false)
            }
            // A screen came to the foreground, or permissions were granted: ask again for the
            // types refused in the background, and listen on Bluetooth if that is allowed now.
            ACTION_REFRESH -> if (AppState.status.value.run == Run.RUNNING) {
                Revival.noteGranted(this)
                enterForeground()
                if (wifiRefusedInBackground && AppState.status.value.wifi?.ok == false) {
                    wifiRefusedInBackground = false
                    worker.execute { restart() }
                }
                worker.execute { listenIfAllowed() }
            } else if (AppState.status.value.run == Run.STARTING) {
                // Started from the background (at boot, after an update) and not running yet:
                // the types now, while the screen is in front. Nothing else asks once it runs.
                Revival.noteGranted(this)
                enterForeground()
            } else if (!nativeRunning && AppState.status.value.run == Run.STOPPED) {
                // The service was started only for this. Not while a start (or a start again,
                // which stops Rust first) is under way: that would destroy the service under it.
                stopUnlessStarted()
            }
            else -> startReceiver(atBoot = intent.getBooleanExtra(EXTRA_AT_BOOT, false))
        }
        // Started again if Android ends the process ([revive] decides whether the receiver is).
        return START_STICKY
    }

    /**
     * Android started the service again after it ended the app's process while the service ran
     * (to free memory, or after a crash). The receiver starts again from the background unless
     * [Revival.decide] keeps it stopped. Android 12 and later restrict foreground services
     * started from the background, but on the emulator (API 31, 35, 36) it let this one into
     * the foreground with the types its last start had; one it refused ([enterForeground]) would
     * stay stopped until a screen of the app opens.
     */
    private fun revive() {
        val now = SystemClock.elapsedRealtime()
        val revoked = Revival.revoked(this)
        val decision = Revival.decide(
            closedByUser = Closing.closedByUser(this),
            running = Revival.running(this),
            run = AppState.status.value.run,
            revoked = revoked,
            restarts = Revival.restarts(this),
            now = now,
        )
        val ended = "Android ended the app's process while the receiver ran${lastExit()}"
        when (decision) {
            Revival.Decision.START -> {
                Revival.noteRestart(this, now)
                note("$ended; starting it again")
                startReceiver(atBoot = true)
            }
            Revival.Decision.REVOKED -> {
                note("$ended; it stays stopped, as ${revoked.joinToString { it.substringAfterLast('.') }} was revoked")
                Revival.stopped(this)
                stopUnlessStarted()
            }
            Revival.Decision.TOO_MANY -> {
                note(
                    "$ended; it stays stopped, as it was started again ${Revival.MAX_RESTARTS} times within " +
                        "${Revival.WINDOW_MS / 60_000} minutes",
                )
                stopUnlessStarted()
            }
            Revival.Decision.CLOSED -> {
                Revival.stopped(this)
                stopUnlessStarted()
            }
            Revival.Decision.NONE -> if (!nativeRunning && AppState.status.value.run == Run.STOPPED) stopUnlessStarted()
        }
    }

    /** Why Android last ended the app's process (Android 11 and later), for the log. */
    private fun lastExit(): String {
        if (Build.VERSION.SDK_INT < 30) return ""
        val exit = runCatching {
            getSystemService(ActivityManager::class.java)?.getHistoricalProcessExitReasons(packageName, 0, 1)?.firstOrNull()
        }.getOrNull() ?: return ""
        // ApplicationExitInfo.REASON_*: 2 a signal, 3 low memory, 4 a crash, 5 a native crash.
        return " (reason ${exit.reason}${exit.description?.takeIf { it.isNotEmpty() }?.let { ": $it" } ?: ""})"
    }

    /**
     * The user removed one of the app's tasks from Recents. Removing the last one closes the
     * app, which stops the receiver (see [Closing]); a task left (the home screen while CarPlay's
     * own task goes, or the other way round) keeps it running.
     */
    override fun onTaskRemoved(rootIntent: Intent?) {
        super.onTaskRemoved(rootIntent)
        val removed = rootIntent?.component?.className
        val remaining = Closing.appTasks(this)
        Log.i(TAG, "task of $removed removed; tasks left: $remaining")
        // Quit removes its task after stopping the receiver; nothing more to do then, unless the
        // app was opened again meanwhile and the receiver is to start once stopped.
        val run = AppState.status.value.run
        val again = synchronized(runLock) { startAfterStop }
        if (Closing.lastTask(removed, remaining) && (run == Run.STARTING || run == Run.RUNNING || again)) {
            stopByUser("the app was removed from Recents")
        }
    }

    /** The user closed the app: stop, and do not start at the next power-on (see [Closing]). */
    private fun stopByUser(why: String) {
        Closing.setClosedByUser(this, true)
        note("$why; stopping the receiver")
        // The user's latest word: a start asked for before this one does not survive it.
        synchronized(runLock) { startAfterStop = false }
        worker.execute { shutdown() }
    }

    /**
     * Runs in the foreground and starts the receiver unless it is already starting or running.
     * While it stops (the app closed and opened again at once), it starts again once stopped.
     */
    private fun startReceiver(atBoot: Boolean) {
        // Started from a screen of the app: it is open again.
        if (!atBoot) Closing.setClosedByUser(this, false)
        if (!enterForeground()) {
            pairAfterStart = false
            stopUnlessStarted()
            return
        }
        synchronized(runLock) {
            when (AppState.status.value.run) {
                Run.STOPPED -> {
                    Revival.started(this, byUser = !atBoot)
                    AppState.update {
                        ReceiverStatus(run = Run.STARTING)
                    }
                    bootRetries = if (atBoot) BOOT_WIFI_RETRY_MS.size else 0
                    worker.execute { startup() }
                }
                Run.STOPPING -> {
                    Revival.started(this, byUser = !atBoot)
                    startAfterStop = true
                }
                Run.STARTING, Run.RUNNING -> {}
            }
        }
    }

    /** What the home screen asked for ([pair]). Opening the window starts the receiver first if needed. */
    private fun pairingStep(intent: Intent) {
        val step = intent.getStringExtra(EXTRA_STEP) ?: STEP_VISIBLE
        val running = AppState.status.value.run == Run.RUNNING
        if (step == STEP_VISIBLE && !running) {
            pairAfterStart = true
            startReceiver(atBoot = false)
            return
        }
        val p = pairing
        if (p == null) {
            pairAfterStart = false
            if (!nativeRunning && AppState.status.value.run == Run.STOPPED) stopUnlessStarted()
            return
        }
        val name = settings?.name ?: Settings.load(this).name
        if (step == STEP_VISIBLE) {
            // Pairing again: what went wrong last time is behind.
            bonding.clearFailure()
            AppState.update { it.copy(pairingFailure = null) }
            p.visible(name)
        }
    }

    /**
     * After a start at boot, a failed Wi-Fi network is tried again a few times: Wi-Fi may still
     * be coming up when Android reports the boot finished. Only while no phone is connecting.
     */
    private fun retryWifiAfterBoot() {
        if (bootRetries <= 0) return
        val delay = BOOT_WIFI_RETRY_MS[BOOT_WIFI_RETRY_MS.size - bootRetries]
        bootRetries--
        Log.i(TAG, "no Wi-Fi network after the start at boot; trying again in ${delay / 1000} s")
        handler.postDelayed({
            val status = AppState.status.value
            if (status.run == Run.RUNNING && status.wifi?.ok == false) worker.execute { restart() }
        }, delay)
    }

    override fun onDestroy() {
        scope.cancel()
        handler.removeCallbacksAndMessages(null)
        if (nativeRunning) worker.execute { shutdown() }
        worker.shutdown()
        super.onDestroy()
    }

    private fun granted(permission: String) =
        ContextCompat.checkSelfPermission(this, permission) == PackageManager.PERMISSION_GRANTED

    /**
     * Runs as a foreground service with as many of its types as Android allows now. Started from
     * the background (at boot), Android 14 refuses the microphone type and Android 15 also media
     * playback; connected device alone is allowed. A screen coming to the foreground asks again
     * ([ACTION_REFRESH]).
     */
    private fun enterForeground(): Boolean {
        val connected = ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE
        val media = connected or ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
        val all = if (Build.VERSION.SDK_INT >= 30 && granted(Manifest.permission.RECORD_AUDIO)) {
            media or ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        } else {
            media
        }
        for (attempt in listOf(all, media, connected).distinct()) {
            try {
                ServiceCompat.startForeground(this, NOTIFICATION_ID, notification(), attempt)
                val names = listOfNotNull(
                    "connected device",
                    "media playback".takeIf { attempt and ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK != 0 },
                    "microphone".takeIf { Build.VERSION.SDK_INT >= 30 && attempt and ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE != 0 },
                )
                val line = "foreground service: ${names.joinToString(", ")}" + if (App.foreground) "" else " (from the background)"
                Log.i(TAG, line)
                AppState.log("I $line")
                return true
            } catch (e: Exception) {
                Log.w(TAG, "startForeground with types $attempt failed", e)
            }
        }
        AppState.update { it.copy(error = "Android did not allow the receiver to run in the background") }
        return false
    }

    private fun startup() {
        val settings = Settings.load(this)
        this.settings = settings
        wifiRefusedInBackground = false
        Audio.init(this)
        HostIcon.setDefault(this)
        AppState.refreshPhones(stateDir(this).path)

        // The Wi-Fi network first: Rust hands its details to the phone.
        val shared = settings.wifiMode == Settings.WIFI_SHARED
        val wifiPart = try {
            val hotspot = !shared && settings.wifiMode == Settings.WIFI_HOTSPOT && LocalHotspot.supported
            val mode = when {
                shared -> Settings.WIFI_SHARED
                hotspot -> Settings.WIFI_HOTSPOT
                else -> Settings.WIFI_DIRECT
            }
            if (!shared) {
                Settings.wifiNameProblem(settings.wifiName, mode)?.let { throw WifiHost.Failure("Wi-Fi name: $it (see Settings)") }
                Settings.passphraseProblem(settings.wifiPassphrase)?.let { throw WifiHost.Failure("Wi-Fi password: $it (see Settings)") }
            }
            val host = WifiHost.forMode(this, mode)
            wifi = host
            val n = if (shared) {
                host.start(settings.homeWifiName, settings.homeWifiPassphrase)
            } else {
                host.start(settings.wifiName, settings.wifiPassphrase)
            }
            network = n
            val band = if (n.frequencyMhz >= 5000) "5 GHz" else "2.4 GHz"
            val note = when {
                hotspot -> " (hotspot; channel as requested, Android does not report the actual one)"
                n.frequencyMhz < 5000 -> " (no 5 GHz channel was available; Apple recommends 5 GHz)"
                else -> ""
            }
            if (n.shared) {
                lastPassphraseFrom = n.passphraseFrom
                sharedPart(n)
            } else {
                Part(true, "${n.ssid}, $band channel ${n.channel}$note")
            }
        } catch (e: Exception) {
            Log.w(TAG, "Wi-Fi", e)
            wifi?.stop()
            wifi = null
            network = null
            // Android 10 to 12 check location access for Wi-Fi Direct; a service started at boot
            // has it only with "Allow all the time". A screen coming up tries again (ACTION_REFRESH).
            wifiRefusedInBackground = !App.foreground
            if (!shared && wifiRefusedInBackground && Build.VERSION.SDK_INT <= 32 && !granted(Manifest.permission.ACCESS_BACKGROUND_LOCATION)) {
                Part(false, "Not created in the background: Android 10 to 12 allow it only with location access all the time. Opening this app creates it.")
            } else {
                Part(false, e.message ?: e.toString())
            }
        }
        AppState.update {
            it.copy(
                wifi = wifiPart, sharedNetwork = network?.takeIf { n -> n.shared }?.ssid?.ifEmpty { null },
                ownNetwork = network?.takeIf { n -> !n.shared }?.ssid, ownPassphrase = network?.takeIf { n -> !n.shared }?.passphrase,
                networkProblem = null, phoneWifi = null, phoneSharedUnusable = null, askHomeNetwork = false,
            )
        }

        // The device keeps its own Bluetooth name; it takes the receiver name only while a new
        // iPhone pairs (PhonePairing). Put back a name left from a run that died mid-pairing.
        PhonePairing.repair(this)
        val link = startBluetooth()
        pairing = PhonePairing(this, handler, ::pairingUnderWay)
        registerPairingReceiver()
        registerAddressReceiver()
        registerBluetoothStateReceiver()

        bonjour = Bonjour(this) { problem -> AppState.update { it.copy(bonjour = Part(false, problem)) } }
        // This device's real address when Android reveals it (it does not to normal apps);
        // without it Rust gives phones a stored pseudo-address.
        val btAddress = BluetoothAddresses.usable(link.address())?.also { PhonePairing.rememberAddress(this, it) }
            ?: PhonePairing.knownAddress(this)
        val config = config(settings, network, btAddress)
        val error = try {
            Native.start(config.toString(), stateDir(this).path, this)
        } catch (e: Throwable) {
            e.toString()
        }
        if (error != null) {
            AppState.update { it.copy(error = error) }
            shutdown()
            return
        }
        nativeRunning = true
        acquireLocks()
        if (network != null) {
            bonjour?.browse(network?.interfaceIndex ?: 0) { Native.phoneFound(it) }
        }
        AppState.update { it.copy(run = Run.RUNNING) }
        refreshNotification()
        if (network == null) retryWifiAfterBoot()
        if (pairAfterStart) {
            pairAfterStart = false
            pairing?.visible(settings.name)
        }
    }

    /** Home-network mode: where the password handed to the iPhone came from (`shared.rs`). */
    private var lastPassphraseFrom: String? = null

    /** For the device report: where the iPhone's home-network password came from. */
    private fun sharedPasswordPath(): String = "password ${SharedNetwork.source(lastPassphraseFrom)}"

    private fun sharedPart(n: WifiNetwork): Part {
        val band = if (n.frequencyMhz >= 5000) "5 GHz" else "2.4 GHz"
        return when {
            n.ssid.isEmpty() && n.transport == "Ethernet" -> Part(true, "Home network over Ethernet; its name will come from the iPhone")
            n.ssid.isEmpty() -> Part(true, "Home network over Wi-Fi, $band; its name will come from the iPhone")
            n.transport == "Ethernet" -> Part(true, "Home network “${n.ssid}”; this device is on it over Ethernet")
            else -> Part(true, "Home network “${n.ssid}” over Wi-Fi, $band")
        }
    }

    /** Home-network mode: the iPhone was asked for its Wi-Fi network, and what came of it. */
    private fun onPhoneWifi(event: JSONObject) {
        fun text(key: String) = if (event.isNull(key)) null else event.optString(key).ifEmpty { null }
        val outcome = event.optString("outcome")
        val ssid = text("ssid")
        val problem = text("problem")
        val shown = when (outcome) {
            "asked" -> "The iPhone was asked to share its Wi-Fi network: allow it on the iPhone"
            "answered" -> if (problem == null) "The iPhone shared “$ssid”" else "The iPhone shared “$ssid”, which cannot be used: $problem"
            "declined" -> "The iPhone did not share its Wi-Fi network"
            "timedOut" -> "The iPhone did not answer within 5 seconds"
            else -> "The iPhone had no Wi-Fi network to share"
        }
        AppState.update {
            it.copy(phoneWifi = outcome, phoneSharedUnusable = if (outcome == "answered" && problem != null) ssid else null)
        }
        if (outcome == "asked") return
        DeviceReport.notePhoneWifi(this, if (outcome == "answered" && problem == null) "shared “$ssid”" else shown)
        if (outcome != "answered" || problem != null) {
            // Ask the user once for what the iPhone did not give.
            worker.execute {
                if (SharedNetwork.ask(this) != null) AppState.update { it.copy(askHomeNetwork = true) }
            }
        }
    }

    /**
     * Home-network mode: the iPhone did not connect over the network it named. Forgets what it
     * gave, so the next start asks it again (as the Linux receiver does); what the user typed
     * stays. True if anything was forgotten.
     */
    private fun forgetPhoneAnswer(): Boolean {
        val s = Settings.load(this)
        if (!s.homeWifiPassphraseFromPhone && !s.homeWifiNameFromPhone) return false
        Settings.prefs(this).edit(commit = true) {
            if (s.homeWifiPassphraseFromPhone) {
                remove("homeWifiPassphrase")
                remove("homeWifiPassphraseSsid")
                remove("homeWifiPassphraseFromPhone")
            }
            if (s.homeWifiNameFromPhone) {
                remove("homeWifiName")
                remove("homeWifiNameFromPhone")
            }
        }
        Log.i(TAG, "forgot the iPhone's home-network answer: it did not connect over it")
        return true
    }

    /** Home-network mode: the network handed to the iPhone; keep what the iPhone shared. */
    private fun onSharedNetwork(event: JSONObject) {
        fun text(key: String) = if (event.isNull(key)) null else event.optString(key).ifEmpty { null }
        val ssid = event.optString("ssid")
        val passphraseFrom = text("passphraseFrom")
        val rememberSsid = text("rememberSsid")
        val rememberPassphrase = text("rememberPassphrase")
        if (rememberSsid != null || rememberPassphrase != null) {
            Settings.prefs(this).edit(commit = true) {
                rememberSsid?.let {
                    putString("homeWifiName", it)
                    putBoolean("homeWifiNameFromPhone", true)
                }
                rememberPassphrase?.let {
                    putString("homeWifiPassphrase", it)
                    putBoolean("homeWifiPassphraseSkipped", false)
                    putString("homeWifiPassphraseSsid", ssid)
                    putBoolean("homeWifiPassphraseFromPhone", true)
                }
            }
        }
        lastPassphraseFrom = passphraseFrom
        val n = network
        AppState.update {
            it.copy(
                sharedNetwork = ssid,
                wifi = n?.let { sharedPart(n.copy(ssid = ssid)) } ?: it.wifi,
                networkProblem = null,
                // The iPhone's late answer gave the password: nothing to ask any more.
                askHomeNetwork = it.askHomeNetwork && passphraseFrom != "device",
            )
        }
        DeviceReport.noteShared(this, "${SharedNetwork.describe(text("ssidFrom"), passphraseFrom)}, ${n?.transport}")
    }

    private fun config(settings: Settings, network: WifiNetwork?, btAddress: String?) = JSONObject().apply {
        val dark = Settings.dark(this@ReceiverService)
        night = dark
        put("name", settings.name)
        put("display", DisplayInfo.json(this@ReceiverService, settings))
        put("nightMode", dark)
        put("rightHandDrive", Settings.rightHandDrive(this@ReceiverService))
        put(
            "hostApp",
            JSONObject()
                .put("enabled", true)
                .put("label", HOST_APP_LABEL)
                .put("icons", JSONArray(HostIcon.files(this@ReceiverService).map { it.path })),
        )
        network?.let { n ->
            put(
                "network",
                JSONObject()
                    .put("ssid", n.ssid)
                    .put("passphrase", n.passphrase)
                    .put("channel", n.channel)
                    .put("shared", n.shared)
                    .put("security", n.security)
                    .put("interface", n.interfaceName)
                    .put("addresses", JSONArray(n.addresses))
                    .apply {
                        n.mac?.let { put("mac", it) }
                        n.askPhone?.let { put("askPhone", JSONObject(it)) }
                    },
            )
        }
        btAddress?.let { put("bluetoothAddress", it) }
        put("microphone", granted(Manifest.permission.RECORD_AUDIO))
        put("inputMode", settings.inputMode)
        put("knobLayout", settings.knobLayout)
        put("verbose", settings.verboseLog)
    }

    private fun shutdown() {
        if (AppState.status.value.run == Run.STOPPED && !nativeRunning) {
            stopUnlessStarted()
            return
        }
        AppState.update { it.copy(run = Run.STOPPING) }
        teardown()
        val again = synchronized(runLock) {
            val again = startAfterStop
            startAfterStop = false
            // Stopped: nothing to bring back if the process ends now. Here, so a start that comes
            // in once the stop is published records the receiver running after this.
            if (!again) Revival.stopped(this)
            AppState.update {
                if (again) {
                    ReceiverStatus(run = Run.STARTING)
                } else {
                    it.copy(
                        run = Run.STOPPED, phase = "waiting", phone = null, pairingCode = null, pairingFailure = null, video = false,
                        hostScreen = false,
                        sharedNetwork = null, networkProblem = null, phoneWifi = null, phoneSharedUnusable = null, askHomeNetwork = false,
                        ownNetwork = null, ownPassphrase = null, address = null, joiningSince = null,
                    )
                }
            }
            again
        }
        AppState.setMetadata(null)
        AppState.setArtwork(null)
        NotificationManagerCompat.from(this).cancel(ALERT_ID)
        if (again) {
            // Asked to start while it stopped: start over, in the foreground it still has.
            Log.i(TAG, "asked to start while stopping; starting again")
            bootRetries = 0
            // The notification said "Stopping" when the start came in.
            refreshNotification()
            startup()
            return
        }
        pairAfterStart = false
        stopUnlessStarted()
    }

    /**
     * Ends the service now that the receiver is stopped, unless it has been asked to start since:
     * by a start handled meanwhile (the receiver is no longer stopped), or by one Android has
     * not delivered yet ([lastStartId] is then not the latest, and [stopSelf] keeps the service).
     */
    private fun stopUnlessStarted() {
        synchronized(runLock) {
            if (AppState.status.value.run != Run.STOPPED) return
            ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
            stopSelf(lastStartId)
        }
    }

    /** Stops what [startup] started; the service itself stays. */
    private fun teardown() {
        if (nativeRunning) {
            Native.stop()
            nativeRunning = false
        }
        bonjour?.stop()
        bonjour = null
        pairing?.cancel()
        pairing = null
        bluetooth?.stop()
        bluetooth = null
        wifi?.stop()
        wifi = null
        network = null
        Video.stop()
        Audio.close(null)
        Microphone.closeAll()
        pairingReceiver?.let { runCatching { unregisterReceiver(it) } }
        pairingReceiver = null
        addressReceiver?.let { runCatching { unregisterReceiver(it) } }
        addressReceiver = null
        bluetoothStateReceiver?.let { runCatching { unregisterReceiver(it) } }
        bluetoothStateReceiver = null
        releaseLocks()
    }

    /** Listens for iPhones on RFCOMM (iAP2) and says in the status whether it does; on the worker. */
    private fun startBluetooth(): BluetoothLink {
        val link = BluetoothLink(this, dialGuard, ::pairingUnderWay)
        val part = link.problem()?.let { Part(false, it) } ?: try {
            link.start()
            bluetooth = link
            Part(true, "Ready")
        } catch (e: Exception) {
            Log.w(TAG, "Bluetooth", e)
            Part(false, e.message ?: e.toString())
        }
        AppState.update { it.copy(bluetooth = part) }
        return link
    }

    /**
     * Bluetooth turned off and on while the receiver runs. Turning off closes the RFCOMM server
     * socket and every iAP2 link; when Bluetooth is back the server listens again, and the
     * receiver dials known iPhones as usual.
     */
    private fun registerBluetoothStateReceiver() {
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                val state = intent.getIntExtra(BluetoothAdapter.EXTRA_STATE, BluetoothAdapter.ERROR)
                worker.execute { bluetoothStateChanged(state) }
            }
        }
        // Exported for the same reason as the pairing receiver; also a protected broadcast.
        ContextCompat.registerReceiver(this, receiver, IntentFilter(BluetoothAdapter.ACTION_STATE_CHANGED), ContextCompat.RECEIVER_EXPORTED)
        bluetoothStateReceiver = receiver
    }

    private fun bluetoothStateChanged(state: Int) {
        if (!nativeRunning) return
        when (state) {
            BluetoothAdapter.STATE_TURNING_OFF, BluetoothAdapter.STATE_OFF -> {
                val link = bluetooth ?: return
                bluetooth = null
                link.stop()
                AppState.update { it.copy(bluetooth = Part(false, "Bluetooth is off")) }
                note("Bluetooth turned off; iPhones cannot reach the receiver over Bluetooth until it is back")
            }
            BluetoothAdapter.STATE_ON -> {
                if (bluetooth != null) return
                val link = startBluetooth()
                when {
                    bluetooth != null -> {
                        bluetoothRetries = 0
                        note("Bluetooth is back on; listening for iPhones again")
                    }
                    // Off again already: the next STATE_ON starts over.
                    link.problem() != null -> bluetoothRetries = 0
                    // The stack may still be starting its services; try again shortly.
                    bluetoothRetries++ < BLUETOOTH_RETRIES -> handler.postDelayed(
                        { worker.execute { bluetoothStateChanged(BluetoothAdapter.STATE_ON) } },
                        BLUETOOTH_RETRY_MS,
                    )
                    else -> {
                        bluetoothRetries = 0
                        note("Bluetooth is back on, but the receiver could not listen: ${AppState.status.value.bluetooth?.text}")
                    }
                }
            }
        }
    }

    /**
     * The receiver runs without its Bluetooth service, which Android may allow now: Nearby
     * devices was refused at the start and allowed since (Fix, or Android's settings; granting
     * does not restart the app), or the start failed. Listens if it can; on the worker.
     */
    private fun listenIfAllowed() {
        if (!nativeRunning || bluetooth != null) return
        if (Build.VERSION.SDK_INT >= 31 && !granted(Manifest.permission.BLUETOOTH_CONNECT)) return
        val before = AppState.status.value.bluetooth?.text
        startBluetooth()
        if (bluetooth != null) {
            bluetoothRetries = 0
            note("listening for iPhones over Bluetooth now (it could not: $before)")
        }
    }

    private fun note(line: String) {
        Log.i(TAG, line)
        AppState.log("I $line")
    }

    /**
     * Starts again, for a Wi-Fi network that failed in the background or just after boot; only
     * while it is still missing and no phone is connecting.
     */
    private fun restart() {
        val status = AppState.status.value
        if (status.run != Run.RUNNING || status.phase != "waiting" || status.wifi?.ok != false) return
        if (pairingUnderWay()) {
            // Starting again would close the Bluetooth service under a pairing: after it.
            handler.postDelayed({ worker.execute { restart() } }, RESTART_AFTER_PAIRING_MS)
            return
        }
        Log.i(TAG, "starting again for the Wi-Fi network" + if (App.foreground) " (the app is in the foreground)" else "")
        AppState.update { ReceiverStatus(run = Run.STARTING) }
        teardown()
        startup()
    }

    private fun registerPairingReceiver() {
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                val device = IntentCompat.getParcelableExtra(intent, BluetoothDevice.EXTRA_DEVICE, BluetoothDevice::class.java)
                when (intent.action) {
                    BluetoothDevice.ACTION_PAIRING_REQUEST -> {
                        val key = intent.getIntExtra(BluetoothDevice.EXTRA_PAIRING_KEY, -1)
                        if (key >= 0) AppState.update { it.copy(pairingCode = "%06d".format(key)) }
                        if (device == null) return
                        val now = SystemClock.elapsedRealtime()
                        // Calls to phones wait until this pairing is done (BluetoothLink.paused).
                        bonding.requested(device.address, nameOf(device), now)
                        AppState.update { it.copy(pairingFailure = null) }
                        note("Android asks to confirm pairing with ${device.address}; calls to paired phones wait until it is done")
                        val window = AppState.pairing.value?.open == true
                        if (dialGuard.pairingRequested(device.address, now, windowOpen = window)) {
                            note(
                                "Android asks to pair ${device.address} again because the receiver called it: the phone no " +
                                    "longer has this pairing. The receiver stops calling it until it pairs again.",
                            )
                            AppState.setHeld(dialGuard.held)
                        }
                    }
                    BluetoothDevice.ACTION_BOND_STATE_CHANGED -> {
                        val state = intent.getIntExtra(BluetoothDevice.EXTRA_BOND_STATE, -1)
                        if (state != BluetoothDevice.BOND_BONDING) AppState.update { it.copy(pairingCode = null) }
                        if (device == null) return
                        val previous = intent.getIntExtra(BluetoothDevice.EXTRA_PREVIOUS_BOND_STATE, -1)
                        val reason = intent.getIntExtra(Bonding.EXTRA_UNBOND_REASON, -1)
                        val outcome = bonding.changed(device.address, nameOf(device), state, previous, reason, SystemClock.elapsedRealtime())
                        if (state != BluetoothDevice.BOND_BONDING && dialGuard.clear(device.address)) {
                            note("${device.address} ${if (state == BluetoothDevice.BOND_BONDED) "paired again" else "lost its bond"}; it may be called again")
                            AppState.setHeld(dialGuard.held)
                        }
                        when (outcome) {
                            Bonding.Outcome.BONDED -> AppState.update { it.copy(pairingFailure = null) }
                            Bonding.Outcome.FAILED -> {
                                note("pairing with ${device.address} ended without a bond: ${Bonding.reasonName(reason)}")
                                AppState.update { it.copy(pairingFailure = bonding.failure) }
                            }
                            null -> {}
                        }
                        pairing?.bondChanged(device, state)
                        if (state == BluetoothDevice.BOND_BONDED) dialAfterBond(device.address)
                    }
                }
            }
        }
        val filter = IntentFilter().apply {
            addAction(BluetoothDevice.ACTION_PAIRING_REQUEST)
            addAction(BluetoothDevice.ACTION_BOND_STATE_CHANGED)
        }
        // Exported: the Bluetooth stack sends these as its own user ID, which a non-exported
        // receiver does not hear from. They are protected broadcasts, so no app can fake them.
        ContextCompat.registerReceiver(this, receiver, filter, ContextCompat.RECEIVER_EXPORTED)
        pairingReceiver = receiver
    }

    /** A device's name as Android has it, if it has one and lets the app read it. */
    private fun nameOf(device: BluetoothDevice): String? = try {
        device.name
    } catch (_: SecurityException) {
        null
    }

    /**
     * Newly paired (from here or from Android's Bluetooth settings). The iPhone usually connects
     * to the receiver's service by itself; if it has not (it may have given up while the code
     * waited to be confirmed here), the receiver calls the iPhone's own, [BOND_DIAL_DELAYS_MS]
     * after the bond, while no phone is connected over Bluetooth or Wi-Fi. A call that finds one
     * under way, or another phone pairing, does nothing; Rust's calls every 15 s go on after.
     */
    private fun dialAfterBond(address: String) {
        for (delay in BOND_DIAL_DELAYS_MS) {
            handler.postDelayed({
                val status = AppState.status.value
                if (nativeRunning && status.run == Run.RUNNING && status.phase == "waiting") bluetooth?.dial(listOf(address))
            }, delay)
        }
    }

    /**
     * Android 12 to 15 announce this device's Bluetooth address to apps with BLUETOOTH_CONNECT
     * each time Bluetooth turns on (a hidden broadcast; Android 16 replaced it). If it arrives,
     * the address is kept and given to phones from the receiver's next start, unless an iPhone
     * has paired with the pseudo-address already (see `State::bluetooth_address` in Rust).
     */
    private fun registerAddressReceiver() {
        if (Build.VERSION.SDK_INT !in 31..35 || !granted(Manifest.permission.BLUETOOTH_CONNECT)) return
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                val reported = intent.getStringExtra(EXTRA_BLUETOOTH_ADDRESS)
                val address = BluetoothAddresses.usable(reported)
                val line = if (address != null) {
                    PhonePairing.rememberAddress(context, address)
                    "Android reported this device's Bluetooth address $address (BLUETOOTH_ADDRESS_CHANGED); " +
                        "used from the next start while no iPhone has paired"
                } else {
                    "BLUETOOTH_ADDRESS_CHANGED without a usable address ($reported)"
                }
                Log.i(TAG, line)
                AppState.log("I $line")
            }
        }
        // Exported for the same reason as the pairing receiver; also a protected broadcast. On the
        // API 35 emulator it arrived each time Bluetooth turned on, and never when not exported.
        ContextCompat.registerReceiver(this, receiver, IntentFilter(ACTION_BLUETOOTH_ADDRESS_CHANGED), ContextCompat.RECEIVER_EXPORTED)
        addressReceiver = receiver
    }

    private fun acquireLocks() {
        wakeLock = getSystemService(PowerManager::class.java)
            ?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "carplay:receiver")
            ?.apply { acquire() }
        wifiLock = getSystemService(WifiManager::class.java)
            ?.createWifiLock(WifiManager.WIFI_MODE_FULL_LOW_LATENCY, "carplay:receiver")
            ?.apply { acquire() }
    }

    private fun releaseLocks() {
        wakeLock?.takeIf { it.isHeld }?.release()
        wakeLock = null
        wifiLock?.takeIf { it.isHeld }?.release()
        wifiLock = null
    }

    /** Android's dark theme changed: CarPlay's night mode follows it. */
    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        val dark = newConfig.uiMode and Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES
        if (nativeRunning && night != null && night != dark) {
            night = dark
            Log.i(TAG, "night mode ${if (dark) "on" else "off"} (Android's dark theme)")
            Native.setNightMode(dark)
        }
    }

    // --- Notification ---

    /** The notification, in the app's language; it is posted again when that changes (see [onCreate]). */
    private fun notification(): Notification {
        val status = AppState.status.value
        val (title, text) = statusText(status, AppState.metadata.value, tv)
        // As the launcher's icon: CarPlay while the phone has the screen; the home screen (with
        // Back to CarPlay) while it is Android's. The action below returns it to the phone.
        val open = if (CarPlayActivity.belongsInFront(status)) {
            Intent(this, CarPlayActivity::class.java)
        } else {
            Intent(this, MainActivity::class.java)
        }
        val builder = NotificationCompat.Builder(this, App.CHANNEL_RECEIVER)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(title)
            .setContentText(text)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setCategory(NotificationCompat.CATEGORY_SERVICE)
            .setContentIntent(PendingIntent.getActivity(this, 0, open, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT))
        nowPlaying(AppState.metadata.value)?.let { builder.setSubText(it) }
        AppState.artwork.value?.let { builder.setLargeIcon(it) }
        if (status.hostScreen) {
            val back = Intent(this, CarPlayActivity::class.java).setAction(CarPlayActivity.ACTION_RETURN)
            builder.addAction(
                0,
                Message("button.back-to-carplay").text(),
                PendingIntent.getActivity(this, 1, back, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT),
            )
        }
        val stop = Intent(this, ReceiverService::class.java).setAction(ACTION_STOP)
        builder.addAction(0, Message("android.notification.stop").text(), PendingIntent.getService(this, 2, stop, PendingIntent.FLAG_IMMUTABLE))
        return builder.build()
    }

    @SuppressLint("MissingPermission") // POST_NOTIFICATIONS is checked first.
    private fun refreshNotification() {
        if (AppState.status.value.run == Run.STOPPED) return
        if (Build.VERSION.SDK_INT >= 33 && !granted(Manifest.permission.POST_NOTIFICATIONS)) return
        runCatching { NotificationManagerCompat.from(this).notify(NOTIFICATION_ID, notification()) }
    }

    @SuppressLint("MissingPermission") // POST_NOTIFICATIONS is checked first.
    private fun alert(text: Message) {
        if (Build.VERSION.SDK_INT >= 33 && !granted(Manifest.permission.POST_NOTIFICATIONS)) return
        val open = Intent(this, CarPlayActivity::class.java).setAction(CarPlayActivity.ACTION_SHOW)
        val pending = PendingIntent.getActivity(this, 3, open, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        // With the screen off, the full-screen intent opens CarPlay; with it on, Android shows
        // the notification on top instead.
        val n = NotificationCompat.Builder(this, App.CHANNEL_ALERTS)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(getString(R.string.app_name))
            .setContentText(text.text())
            .setAutoCancel(true)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setContentIntent(pending)
            .setFullScreenIntent(pending, true)
            .build()
        runCatching { NotificationManagerCompat.from(this).notify(ALERT_ID, n) }
    }

    // --- Callbacks from Rust (receiver threads) ---

    override fun onEvent(json: String) {
        val event = try {
            JSONObject(json)
        } catch (e: Exception) {
            Log.w(TAG, "bad event $json", e)
            return
        }
        when (event.optString("type")) {
            "status" -> {
                fun text(key: String) = if (event.isNull(key)) null else event.optString(key).ifEmpty { null }
                val phase = event.optString("phase")
                // The phone left: "CarPlay is ready" (or "took the screen back") no longer holds.
                if (phase != "connected" && AppState.status.value.phase == "connected") {
                    NotificationManagerCompat.from(this).cancel(ALERT_ID)
                }
                AppState.update {
                    it.copy(
                        phase = phase,
                        phone = text("phone"),
                        address = text("address"),
                        newPhone = event.optBoolean("newPhone"),
                        joiningSince = if (phase == "joining") it.joiningSince ?: SystemClock.elapsedRealtime() else null,
                    )
                }
                AppState.refreshPhones(stateDir(this).path)
                if (event.optString("phase") == "connected" && network?.shared == true) {
                    DeviceReport.noteSharedResult(this, "connected (${sharedPasswordPath()})")
                }
                refreshNotification()
            }
            "metadata" -> {
                AppState.setMetadata(runCatching { JSONObject(event.getString("json")) }.getOrNull())
                refreshNotification()
            }
            "advertise" -> {
                val txt = event.optJSONArray("txt") ?: JSONArray()
                val pairs = (0 until txt.length()).map { i ->
                    val pair = txt.getJSONArray(i)
                    pair.getString(0) to pair.getString(1)
                }
                if (network?.shared == true) {
                    // Not on the home network: every AirPlay sender there would list the
                    // receiver. The iPhone gets the address over Bluetooth (0x4301).
                    AppState.update { it.copy(bonjour = Part(true, "Not advertised on the home network")) }
                } else {
                    AppState.update { it.copy(bonjour = Part(true, "Advertising on port ${event.getInt("port")}")) }
                    bonjour?.advertise(event.getString("name"), event.getInt("port"), pairs)
                }
            }
            "dialPhones" -> {
                // Not while a phone pairs (BluetoothLink.paused); Rust asks again in 15 s.
                val list = event.optJSONArray("addresses") ?: JSONArray()
                bluetooth?.dial((0 until list.length()).map { list.getString(it) })
            }
            "bluetoothClose" -> bluetooth?.close(event.getLong("conn"))
            "phoneIdentified" -> {
                pairing?.identified(event.getString("address"))
                bonding.clearFailure()
                AppState.update { it.copy(pairingFailure = null) }
                AppState.refreshPhones(stateDir(this).path)
            }
            "phones" -> AppState.refreshPhones(stateDir(this).path)
            "disableBluetooth" -> bluetooth?.closePeer(event.getString("address"))
            "hostScreen" -> {
                val open = event.getBoolean("open")
                AppState.update { it.copy(hostScreen = open) }
                if (open) {
                    // Back held on a remote: the receiver's screen, once Back is let go.
                    if (event.optBoolean("receiver")) {
                        if (!CarPlayActivity.backHeld) CarPlayActivity.showReceiver(this)
                    } else {
                        goHome()
                    }
                } else if (event.optBoolean("byPhone")) {
                    if (!showCarPlay()) alert(Message("android.notification.screen-back"))
                }
                refreshNotification()
            }
            "networkProblem" -> {
                // Sent to the network and not connected, or no network to send it to (that one goes
                // with its Bluetooth link: Rust sends no message then).
                val message = if (event.isNull("message")) null else event.optString("message").ifEmpty { null }
                val noConnection = event.optBoolean("noConnection")
                AppState.update { it.copy(networkProblem = message?.let { m -> NetworkProblem(m, noConnection) }) }
                val forgot = noConnection && forgetPhoneAnswer()
                if (message != null) {
                    DeviceReport.noteSharedResult(
                        this,
                        if (noConnection) {
                            "did not connect (${sharedPasswordPath()}): $message" + if (forgot) " (the iPhone's answer was forgotten)" else ""
                        } else {
                            "no network to hand over: $message"
                        },
                    )
                }
            }
            "phoneWifi" -> onPhoneWifi(event)
            "sharedNetwork" -> onSharedNetwork(event)
            "videoStop" -> Video.stop()
            "audioClose" -> Audio.close(if (event.isNull("stream")) null else event.getLong("stream"))
            "duck" -> Audio.duck(event.getDouble("gain").toFloat())
            "micOpen" -> Microphone.open(
                event.getLong("stream"),
                event.optString("codec", "pcm"),
                event.getInt("sampleRate"),
                event.getInt("channels"),
                event.optInt("framesPerPacket", event.getInt("sampleRate") / OpusEncoder.PACKETS_PER_SECOND),
                event.optInt("bitrate"),
                event.optString("audioType"),
                allowed = granted(Manifest.permission.RECORD_AUDIO),
            )
            "micClose" -> Microphone.close(event.getLong("stream"))
            "stopped" -> {
                AppState.update { it.copy(error = event.optString("reason")) }
                worker.execute { shutdown() }
            }
        }
    }

    override fun onLog(priority: Int, message: String) {
        Log.println(priority, "carplay", message)
        val level = when (priority) {
            6 -> "E"
            5 -> "W"
            4 -> "I"
            3 -> "D"
            else -> "V"
        }
        AppState.log("$level $message")
    }

    override fun onVideoConfig(mime: String, csd0: ByteArray, csd1: ByteArray?, width: Int, height: Int) {
        val wasActive = AppState.status.value.video
        Video.configure(mime, csd0, csd1, width, height)
        if (!wasActive) {
            refreshNotification()
            // On screen by itself: from the app's own screens, or over other apps when allowed.
            if (!App.foreground && !showCarPlay()) alert(Message("android.notification.ready"))
        }
    }

    override fun onVideoFrame(data: ByteArray, ptsUs: Long) = Video.frame(data, ptsUs)

    override fun onAudioOpen(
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
    ) = Audio.open(
        stream, mime, sampleRate, channels, listOfNotNull(csd0, csd1, csd2), audioType, streamType, duckable,
        clockRate, cushionMinMs, cushionMaxMs,
    )

    override fun onAudio(stream: Long, data: ByteArray, timestamp: Int) = Audio.packet(stream, data, timestamp)

    override fun onBluetoothWrite(conn: Long, data: ByteArray) {
        bluetooth?.write(conn, data)
    }

    override fun onArtwork(data: ByteArray?) {
        val bitmap = data?.let { bytes ->
            // Decode at most about 512 px on a side: it is only a notification icon.
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
            var sample = 1
            while (maxOf(bounds.outWidth, bounds.outHeight) / (sample * 2) >= 512) sample *= 2
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, BitmapFactory.Options().apply { inSampleSize = sample })
        }
        AppState.setArtwork(bitmap)
        refreshNotification()
    }

    /** Leaves CarPlay for the launcher (the user opened the host app on the phone). */
    private fun goHome() {
        val home = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_HOME).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        runCatching { startActivity(home) }.onFailure { Log.w(TAG, "cannot show the launcher", it) }
    }

    /** Brings the CarPlay screen forward (Android may refuse while the app is in the background). */
    private fun showCarPlay(): Boolean {
        // Android 10 and later let a background app open a screen only with "display over other
        // apps" (among exemptions that do not apply here); without it the start is dropped silently.
        if (!App.foreground && !android.provider.Settings.canDrawOverlays(this)) return false
        val intent = Intent(this, CarPlayActivity::class.java)
            .setAction(CarPlayActivity.ACTION_SHOW)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_REORDER_TO_FRONT)
        return runCatching { startActivity(intent) }.onFailure { Log.w(TAG, "cannot show CarPlay", it) }.isSuccess
    }

    companion object {
        private const val TAG = "carplay-service"
        const val ACTION_START = "rs.carplay.receiver.action.START"
        const val ACTION_STOP = "rs.carplay.receiver.action.STOP"
        const val ACTION_REFRESH = "rs.carplay.receiver.action.REFRESH"
        const val ACTION_PAIR = "rs.carplay.receiver.action.PAIR"
        const val ACTION_RESTART = "rs.carplay.receiver.action.RESTART"
        const val ACTION_STOP_AND_START = "rs.carplay.receiver.action.STOP_AND_START"
        private const val EXTRA_AT_BOOT = "atBoot"
        private const val EXTRA_STEP = "step"
        const val STEP_VISIBLE = "visible"

        /** The host app's name in the CarPlay dock. */
        const val HOST_APP_LABEL = "Android"
        private const val ACTION_BLUETOOTH_ADDRESS_CHANGED = "android.bluetooth.adapter.action.BLUETOOTH_ADDRESS_CHANGED"
        private const val EXTRA_BLUETOOTH_ADDRESS = "android.bluetooth.adapter.extra.BLUETOOTH_ADDRESS"
        private val BOOT_WIFI_RETRY_MS = longArrayOf(15_000, 30_000, 60_000)
        private const val NOTIFICATION_ID = 1
        private const val ALERT_ID = 2
        /** When to call a newly bonded iPhone that has not connected by itself (see [dialAfterBond]). */
        private val BOND_DIAL_DELAYS_MS = longArrayOf(3_000, 10_000, 20_000)

        /** How soon a start again put off by a pairing under way looks again. */
        private const val RESTART_AFTER_PAIRING_MS = 5_000L

        /** Tries, and the time between them, to listen again once Bluetooth is back on. */
        private const val BLUETOOTH_RETRIES = 3
        private const val BLUETOOTH_RETRY_MS = 2_000L

        fun stateDir(context: Context) = File(context.filesDir, "carplay")

        /**
         * Starts the receiver. [atBoot]: Android started the app, at boot or after an update
         * ([BootReceiver]) or after it ended the app's process ([revive]), not the user, so a
         * close by the user stays recorded ([Closing]) and a Wi-Fi network that fails is tried
         * again ([retryWifiAfterBoot]).
         */
        fun start(context: Context, atBoot: Boolean = false) {
            val intent = Intent(context, ReceiverService::class.java).setAction(ACTION_START).putExtra(EXTRA_AT_BOOT, atBoot)
            ContextCompat.startForegroundService(context, intent)
        }

        fun stop(context: Context) {
            context.startService(Intent(context, ReceiverService::class.java).setAction(ACTION_STOP))
        }

        /** Starts again with saved settings (or starts, if stopped). */
        fun restart(context: Context) {
            val intent = Intent(context, ReceiverService::class.java).setAction(ACTION_RESTART)
            runCatching { ContextCompat.startForegroundService(context, intent) }.onFailure { Log.w(TAG, "restart", it) }
        }

        /**
         * Restart in Settings: stops the receiver and starts it again (starts it, if stopped).
         * Unlike [stop], the app stays open: nothing is recorded in [Closing].
         */
        fun stopAndStart(context: Context) {
            val intent = Intent(context, ReceiverService::class.java).setAction(ACTION_STOP_AND_START)
            runCatching { ContextCompat.startForegroundService(context, intent) }.onFailure { Log.w(TAG, "stop and start", it) }
        }

        /**
         * A step of pairing a new iPhone, from the home screen: [STEP_VISIBLE] once Android made
         * the device visible (starts the receiver first if it is stopped).
         */
        fun pair(context: Context, step: String) {
            val intent = Intent(context, ReceiverService::class.java).setAction(ACTION_PAIR).putExtra(EXTRA_STEP, step)
            runCatching {
                if (step == STEP_VISIBLE && AppState.status.value.run == Run.STOPPED) {
                    ContextCompat.startForegroundService(context, intent)
                } else {
                    context.startService(intent)
                }
            }.onFailure { Log.w(TAG, "pair $step", it) }
        }

        /**
         * From a screen in the foreground, or after permissions were granted: lets the running
         * service take every type it uses, and listen on Bluetooth if it does not yet.
         */
        fun refresh(context: Context) {
            runCatching { context.startService(Intent(context, ReceiverService::class.java).setAction(ACTION_REFRESH)) }
                .onFailure { Log.w(TAG, "refresh", it) }
        }

        /**
         * Title and text for the notification and the CarPlay screen's message, as catalog
         * messages ([statusText] shows them); no text while stopping or stopped. [tv]: the device
         * is a TV ([Tv.isTv]).
         */
        fun statusMessages(status: ReceiverStatus, metadata: JSONObject?, tv: Boolean): Pair<Message, Message?> {
            val phone = status.phone ?: metadata?.optJSONObject("phone")?.optString("name")?.takeIf { it.isNotEmpty() }
                ?: HomeModel.UNNAMED_PHONE
            return when {
                status.run == Run.STARTING -> Message("status.starting") to Message("android.notification.starting")
                status.run == Run.STOPPING -> Message("status.stopping") to null
                status.run == Run.STOPPED -> Message("android.notification.stopped") to null
                status.pairingCode != null ->
                    Message("android.notification.pairing") to Message("android.notification.confirm-code", "code" to status.pairingCode)
                status.phase == "connected" && status.hostScreen ->
                    Message("android.notification.connected", "phone" to phone) to Message("android.notification.showing-android")
                status.phase == "connected" ->
                    Message("android.notification.connected", "phone" to phone) to Message("android.notification.running")
                status.phase == "joining" && status.sharedNetwork != null ->
                    Message("android.notification.connecting", "phone" to phone) to
                        Message("android.notification.joining-network", "network" to status.sharedNetwork)
                status.phase == "joining" ->
                    Message("android.notification.connecting", "phone" to phone) to
                        Message(if (tv) "android.notification.joining.tv" else "android.notification.joining.car")
                status.phase == "bluetooth" ->
                    Message("android.notification.talking", "phone" to phone) to Message("android.notification.bluetooth")
                else -> Message("android.notification.waiting") to Message("android.notification.waiting-detail")
            }
        }

        /**
         * [statusMessages] in the app's language. A stop's reason, under the title, stays in
         * English, as under Details on the home screen.
         */
        fun statusText(status: ReceiverStatus, metadata: JSONObject?, tv: Boolean): Pair<String, String> {
            val (title, text) = statusMessages(status, metadata, tv)
            val reason = if (status.run == Run.STOPPED) status.error.orEmpty() else ""
            return title.text() to (text?.text() ?: reason)
        }

        /**
         * "Title, Artist" when the phone reports now playing over iAP2 (`nowPlaying.mediaItem`,
         * see `reported.rs`), else the playing app's name, else null.
         */
        fun nowPlaying(metadata: JSONObject?): String? {
            val playing = metadata?.optJSONObject("nowPlaying") ?: return null
            val item = playing.optJSONObject("mediaItem")
            val title = item?.optString("title").orEmpty()
            val artist = item?.optString("artist").orEmpty()
            val app = playing.optJSONObject("playback")?.optString("appName").orEmpty()
            return listOf(title, artist).filter { it.isNotEmpty() }.joinToString(", ").ifEmpty { app.ifEmpty { null } }
        }
    }
}
