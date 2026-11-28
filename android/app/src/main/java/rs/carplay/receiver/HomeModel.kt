package rs.carplay.receiver

/**
 * What the home screen (`crates/carplay-ui`, painted by [HomeView]) shows, worked out from the
 * receiver's status, the pairing window, the known iPhones and what the device allows, and
 * written as the JSON `crates/carplay-android/src/home.rs` reads (`ModelJson`). Pure, so the
 * JVM tests cover it.
 *
 * Its words are catalog messages ([Message], keys in `crates/carplay-ui/locales/en.toml`), which
 * the home screen shows in its language; names, network names and numbers go into them only as
 * placeholders, and a sentence that names the device has a message per kind ([Device.pick]).
 * The technical details stay in English, as in the log. Copy follows docs/design/ui.md: what
 * happened, then what to do; plain words; iPhone screens and buttons in bold (`*Settings*`); curly
 * quotes. A placeholder's value is shown as it is, asterisks and all.
 */
data class HomeModel(
    val receiverName: String,
    val connection: Connection,
    val phones: List<Phone>,
    val screen: Size?,
    val screenAutomatic: Boolean,
    val findings: List<Finding>,
    val bluetooth: Boolean,
    val dark: Boolean,
    val canQuit: Boolean,
    val pairingWindowSecs: Int,
    val platformSettings: Message?,
    /** What the screens call this device after "this": "car", or "TV". */
    val deviceNoun: String,
    /** What iPhones list while they pair, when Android kept the device's own Bluetooth name. */
    val pairingName: String?,
    /**
     * The pairing code is confirmed on this device too, in Android's own dialog (an app cannot
     * confirm it: `setPairingConfirmation` needs `BLUETOOTH_PRIVILEGED`). Always true here; the
     * code card then says to tap Pair on this device first.
     */
    val confirmCodeHere: Boolean = true,
    /** The Language setting ([Settings.language]). */
    val language: String = AppLanguage.AUTOMATIC,
    /** What Automatic stands for ([AppLanguage.systemLocale]): a BCP 47 tag, or null. */
    val systemLocale: String? = null,
) {
    sealed interface Connection {
        data class Starting(val text: Message) : Connection
        data object Idle : Connection
        data class Pairing(val secondsLeft: Int?) : Connection
        data class PairingCode(val code: String) : Connection
        /** [justPaired]: the phone paired just now; else a known one is reconnecting. */
        data class Connecting(val phone: String?, val justPaired: Boolean = false) : Connection
        data class CarPlay(val phone: String, val inFront: Boolean) : Connection
    }

    data class Phone(val name: String, val address: String, val connected: Boolean, val carplayKey: Boolean)

    data class Size(val width: Int, val height: Int)

    /** What [Finding.fix] does when the user presses Fix, in the order [MainActivity] runs them. */
    enum class Fix { PERMISSIONS, BLUETOOTH_ON, LOCATION_ON, BACKGROUND_LOCATION, OVERLAY, RESTART }

    /** A problem: [title] and [detail] in the screen's language, [technical] (under Details) in English. */
    data class Finding(
        val id: String,
        val title: Message,
        val detail: Message,
        val fix: Fix? = null,
        val technical: String = "",
    )

    /** The JSON for `Native.homeModel`. */
    fun json(): String = buildString {
        append('{')
        field("receiverName", str(receiverName)).append(',')
        field(
            "connection",
            when (val c = connection) {
                is Connection.Starting -> obj("state" to str("starting"), "text" to c.text.json())
                Connection.Idle -> obj("state" to str("idle"))
                is Connection.Pairing -> obj("state" to str("pairing"), "secondsLeft" to (c.secondsLeft?.toString() ?: "null"))
                is Connection.PairingCode -> obj("state" to str("pairingCode"), "code" to str(c.code))
                is Connection.Connecting -> obj(
                    "state" to str("connecting"),
                    "phone" to (c.phone?.let(::str) ?: "null"),
                    "justPaired" to c.justPaired.toString(),
                )
                is Connection.CarPlay -> obj("state" to str("carPlay"), "phone" to str(c.phone), "inFront" to c.inFront.toString())
            },
        ).append(',')
        field(
            "phones",
            phones.joinToString(",", "[", "]") {
                obj(
                    "name" to str(it.name),
                    "address" to str(it.address),
                    "connected" to it.connected.toString(),
                    "carplayKey" to it.carplayKey.toString(),
                )
            },
        ).append(',')
        field(
            "settings",
            obj(
                "name" to str(receiverName),
                "screen" to (screen?.let { obj("width" to it.width.toString(), "height" to it.height.toString()) } ?: "null"),
                "screenAutomatic" to screenAutomatic.toString(),
                "language" to str(language),
            ),
        ).append(',')
        field(
            "findings",
            findings.joinToString(",", "[", "]") {
                obj(
                    "id" to str(it.id),
                    "title" to it.title.json(),
                    "detail" to it.detail.json(),
                    "fixable" to (it.fix != null).toString(),
                    "technical" to str(it.technical),
                )
            },
        ).append(',')
        field("bluetooth", bluetooth.toString()).append(',')
        field("dark", dark.toString()).append(',')
        field("canQuit", canQuit.toString()).append(',')
        field("pairingWindowSecs", pairingWindowSecs.toString()).append(',')
        field("platformSettings", platformSettings?.json() ?: "null").append(',')
        field("deviceNoun", str(deviceNoun)).append(',')
        field("pairingName", pairingName?.let(::str) ?: "null").append(',')
        field("confirmCodeHere", confirmCodeHere.toString()).append(',')
        field("systemLocale", systemLocale?.let(::str) ?: "null")
        append('}')
    }

    private fun StringBuilder.field(name: String, value: String): StringBuilder = append(str(name)).append(':').append(value)

    private fun obj(vararg fields: Pair<String, String>): String =
        fields.joinToString(",", "{", "}") { (name, value) -> "${str(name)}:$value" }

    companion object {
        /** The row in Settings that opens the app's own page (device report and log). */
        val PLATFORM_SETTINGS = Message("settings.platform.device-report")

        /** The kind of device, as `home.rs` reads it (`DeviceJson`): a head unit (or a phone or tablet standing in for one). */
        const val CAR = "car"

        /** A television. */
        const val TV = "TV"

        private fun noun(device: Device) = if (device.tv) TV else CAR

        /** How long the phone may take to join the Wi-Fi Direct network before the name and password are shown. */
        const val JOIN_HELP_MS = 30_000L

        /** What the screens call a phone that has not said its name (as on Linux). */
        const val UNNAMED_PHONE = "iPhone"

        /** A JSON string. */
        fun str(text: String): String = buildString {
            append('"')
            for (c in text) {
                when {
                    c == '"' -> append("\\\"")
                    c == '\\' -> append("\\\\")
                    c == '\n' -> append("\\n")
                    c < ' ' -> append("\\u%04x".format(c.code))
                    else -> append(c)
                }
            }
            append('"')
        }

        /** Builds the model. */
        fun build(i: Inputs): HomeModel {
            val s = i.status
            val connection = connection(i)
            val connected = (connection as? Connection.CarPlay)?.let { s.address }
            val phones = i.phones.map { known ->
                Phone(
                    name = known.name ?: i.bondedNames[known.address] ?: UNNAMED_PHONE,
                    address = known.address,
                    connected = connected != null && connected.equals(known.address, ignoreCase = true),
                    carplayKey = known.carplayKey,
                )
            }.sortedBy { !it.connected }
            val override = i.settings.overrideSize
            return HomeModel(
                receiverName = i.settings.name,
                connection = connection,
                phones = phones,
                screen = if (override) Size(i.settings.overrideWidth, i.settings.overrideHeight) else i.automaticSize,
                screenAutomatic = !override,
                findings = findings(i),
                bluetooth = i.device.bluetoothPresent && i.device.bluetoothOn && i.device.missingNearby.isEmpty() &&
                    s.bluetooth?.ok != false,
                dark = i.device.dark,
                // Every device: closing the app is how a phone or tablet stops the receiver
                // (Closing); the notification's Stop is not there when notifications are off.
                canQuit = true,
                pairingWindowSecs = (PairingWindow.TIMEOUT_MS / 1000).toInt(),
                platformSettings = PLATFORM_SETTINGS,
                deviceNoun = noun(i.device),
                // Android refused the receiver name (or the device already had another one):
                // iPhones list the device's own Bluetooth name while they pair.
                pairingName = i.pairing?.takeIf { it.open }?.shownName?.takeIf { it != i.settings.name },
                language = i.settings.language,
                systemLocale = i.systemLocale,
            )
        }

        private fun connection(i: Inputs): Connection {
            val s = i.status
            val pairing = i.pairing
            return when {
                s.run == Run.STARTING -> Connection.Starting(Message("status.starting"))
                s.run == Run.STOPPING -> Connection.Starting(Message("status.stopping"))
                // Not carplay-ui's `Stopped` ("CarPlay can’t start", only Quit left, no Settings
                // or iPhones): here Fix starts the receiver ([findings] always has "stopped"
                // first, so the screen says "Fix the problem above to continue"), and Settings
                // and Forget work while it is stopped.
                s.run == Run.STOPPED -> Connection.Starting(Message("status.not-running"))
                s.pairingCode != null -> Connection.PairingCode(s.pairingCode)
                s.phase == "connected" -> Connection.CarPlay(s.phone ?: UNNAMED_PHONE, inFront = carPlayInFront(s))
                // Only a phone that just paired is walked through the pairing guide's last step.
                s.phase == "joining" || s.phase == "bluetooth" -> Connection.Connecting(s.phone, justPaired = s.newPhone)
                pairing?.open == true -> Connection.Pairing(((pairing.deadline - i.now).coerceAtLeast(0) + 999).div(1000).toInt())
                else -> Connection.Idle
            }
        }

        /**
         * `inFront` of a running session (`carplay-ui`'s `Connection::CarPlay`): true draws
         * "Starting CarPlay" (the picture appears by itself), false "CarPlay is running" with
         * Back to CarPlay and Disconnect. False while the user has given the screen to Android
         * (the dock's Android icon, or Back held), as on Linux (`Media::publish`): the phone may
         * stop its picture then (a screen TEARDOWN ends `video`), and Back to CarPlay asks for it
         * again. Also false while the picture runs and this screen is in front of it (CarPlay's
         * own task went to the background): Back to CarPlay brings it forward.
         */
        fun carPlayInFront(s: ReceiverStatus): Boolean = !s.hostScreen && !s.video

        /** What is wrong, most important first. */
        fun findings(i: Inputs): List<Finding> = buildList {
            val s = i.status
            val d = i.device
            if (s.run == Run.STOPPED) {
                add(
                    Finding(
                        "stopped",
                        Message("android.finding.stopped.title"),
                        Message(if (s.error != null) "android.finding.stopped.detail-error" else "android.finding.stopped.detail"),
                        Fix.RESTART,
                        s.error.orEmpty(),
                    ),
                )
            }
            if (d.developmentIdentity) {
                add(
                    Finding(
                        "identity",
                        Message("android.finding.test-build.title"),
                        Message("android.finding.test-build.detail"),
                        technical = "MFi identity: development (self-signed)",
                    ),
                )
            }
            if (!d.bluetoothPresent) {
                add(
                    Finding(
                        "no-bluetooth",
                        Message("android.finding.no-bluetooth.title"),
                        Message("android.finding.no-bluetooth.detail"),
                    ),
                )
            } else if (d.missingNearby.isNotEmpty()) {
                add(
                    Finding(
                        "nearby",
                        Message("android.finding.nearby.title"),
                        Message("android.finding.nearby.detail"),
                        Fix.PERMISSIONS,
                        d.missingNearby.joinToString(", "),
                    ),
                )
            } else if (!d.bluetoothOn) {
                add(
                    Finding(
                        "bluetooth-off",
                        Message("android.finding.bluetooth-off.title"),
                        Message("android.finding.bluetooth-off.detail"),
                        Fix.BLUETOOTH_ON,
                    ),
                )
            }
            if (i.heldPhones.isNotEmpty()) {
                val names = i.heldPhones.sorted().map { address ->
                    i.phones.firstOrNull { it.address.equals(address, ignoreCase = true) }?.name
                        ?: i.bondedNames[address.uppercase()]
                        ?: address
                }
                add(
                    Finding(
                        "pair-again",
                        if (names.size == 1) {
                            Message("android.finding.pair-again.title", "phone" to names[0])
                        } else {
                            Message("android.finding.pair-again.title-count", "count" to names.size)
                        },
                        Message(d.pick("android.finding.pair-again.detail.car", "android.finding.pair-again.detail.tv"), "count" to names.size),
                        technical = i.heldPhones.sorted().joinToString(", "),
                    ),
                )
            }
            s.pairingFailure?.let { failed ->
                // What the iPhone lists the device as: the name it had while it paired. The
                // steps are Apple's for unpairing an accessory (iPhone User Guide, "Connect
                // iPhone to Bluetooth accessories").
                val listed = i.pairing?.shownName ?: i.settings.name
                add(
                    Finding(
                        "pairing-failed",
                        failed.name?.let { Message("android.finding.pairing-failed.title-named", "phone" to it) }
                            ?: Message("android.finding.pairing-failed.title"),
                        Message(
                            d.pick("android.finding.pairing-failed.detail.car", "android.finding.pairing-failed.detail.tv"),
                            "name" to listed,
                        ),
                        technical = "Android’s bond with ${failed.address} ended: ${Bonding.reasonName(failed.reason)}",
                    ),
                )
            }
            if (d.missingLocation.isNotEmpty()) {
                add(
                    Finding(
                        "location",
                        Message("android.finding.location.title"),
                        Message(
                            if (d.tv) "android.finding.location.detail-home-network" else "android.finding.location.detail-own-network",
                        ),
                        Fix.PERMISSIONS,
                        d.missingLocation.joinToString(", "),
                    ),
                )
            } else if (d.locationOff) {
                add(
                    Finding(
                        "location-off",
                        Message("android.finding.location-off.title"),
                        Message("android.finding.location-off.detail"),
                        Fix.LOCATION_ON,
                        "Android’s location setting is off (LocationManager.isLocationEnabled)",
                    ),
                )
            } else if (d.backgroundLocationNeeded) {
                add(
                    Finding(
                        "background-location",
                        Message("android.finding.background-location.title"),
                        Message("android.finding.background-location.detail"),
                        Fix.BACKGROUND_LOCATION,
                        "ACCESS_BACKGROUND_LOCATION",
                    ),
                )
            }
            if (s.run == Run.RUNNING) {
                s.wifi?.takeIf { !it.ok }?.let {
                    add(
                        Finding(
                            "wifi",
                            Message("android.finding.wifi.title"),
                            Message("android.finding.wifi.detail"),
                            Fix.RESTART,
                            it.text,
                        ),
                    )
                }
                s.bonjour?.takeIf { !it.ok }?.let {
                    add(
                        Finding(
                            "bonjour",
                            Message("android.finding.bonjour.title"),
                            Message("android.finding.bonjour.detail"),
                            Fix.RESTART,
                            it.text,
                        ),
                    )
                }
                s.networkProblem?.takeIf { it.noConnection }?.let { problem ->
                    val ssid = s.sharedNetwork
                    add(
                        Finding(
                            "network",
                            Message("android.finding.network.title"),
                            if (ssid != null) {
                                Message("android.finding.network.detail-network", "network" to ssid)
                            } else {
                                Message(d.pick("android.finding.network.detail.car", "android.finding.network.detail.tv"))
                            },
                            technical = problem.message,
                        ),
                    )
                }
                // No network to send the iPhone to: it named none that can be used, and Android shows
                // none. The Linux receiver's words (`no_network_finding`), but for what to do: here
                // the app's own dialog asks for the network (MainActivity's HomeNetwork).
                s.networkProblem?.takeIf { !it.noConnection }?.let { problem ->
                    val unusable = s.phoneSharedUnusable
                    add(
                        Finding(
                            "shared-network-not-shared",
                            if (unusable != null) {
                                Message("finding.shared-network-not-shared.title-unusable")
                            } else {
                                Message("finding.shared-network-not-shared.title")
                            },
                            if (unusable != null) {
                                Message("finding.shared-network-not-shared.detail-unusable", "network" to unusable)
                            } else {
                                Message(
                                    d.pick(
                                        "android.finding.shared-network-not-shared.detail.car",
                                        "android.finding.shared-network-not-shared.detail.tv",
                                    ),
                                )
                            },
                            technical = problem.message,
                        ),
                    )
                }
                if (s.phoneWifi == PHONE_WIFI_ASKED) {
                    add(
                        Finding(
                            "phone-wifi",
                            Message("android.finding.phone-wifi.title"),
                            Message(d.pick("android.finding.phone-wifi.detail.car", "android.finding.phone-wifi.detail.tv")),
                        ),
                    )
                }
                val joining = s.joiningSince
                if (s.phase == "joining" && joining != null && i.now - joining >= JOIN_HELP_MS && s.sharedNetwork == null &&
                    i.wifiName != null
                ) {
                    add(
                        Finding(
                            "wifi-join",
                            Message(d.pick("android.finding.wifi-join.title.car", "android.finding.wifi-join.title.tv")),
                            Message("android.finding.wifi-join.detail", "network" to i.wifiName, "password" to i.wifiPassphrase.orEmpty()),
                        ),
                    )
                }
            }
            if (d.missingNotifications.isNotEmpty()) {
                add(
                    Finding(
                        "notifications",
                        Message("android.finding.notifications.title"),
                        Message("android.finding.notifications.detail"),
                        Fix.PERMISSIONS,
                        d.missingNotifications.joinToString(", "),
                    ),
                )
            }
            if (d.missingMicrophone.isNotEmpty()) {
                add(
                    Finding(
                        "microphone",
                        Message("android.finding.microphone.title"),
                        Message("android.finding.microphone.detail"),
                        Fix.PERMISSIONS,
                        d.missingMicrophone.joinToString(", "),
                    ),
                )
            }
            if (!d.overlayAllowed) {
                add(
                    Finding(
                        "overlay",
                        Message("android.finding.overlay.title"),
                        Message("android.finding.overlay.detail"),
                        Fix.OVERLAY,
                        "SYSTEM_ALERT_WINDOW",
                    ),
                )
            }
        }

        /**
         * Whether Android's location setting stops the receiver's own network: Android 10 to 12
         * create a Wi-Fi Direct group only with it on, even with the location permission
         * (13 and later check `NEARBY_WIFI_DEVICES`); home-network mode creates none.
         */
        fun locationOff(sdk: Int, wifiMode: String, locationEnabled: Boolean): Boolean =
            sdk <= 32 && wifiMode != Settings.WIFI_SHARED && !locationEnabled

        /** [ReceiverStatus.phoneWifi] while the iPhone asks its user whether to share the network. */
        const val PHONE_WIFI_ASKED = "asked"
    }

    /** What the device allows and has, read by [MainActivity]. */
    data class Device(
        val tv: Boolean,
        val dark: Boolean,
        val bluetoothPresent: Boolean,
        val bluetoothOn: Boolean,
        val overlayAllowed: Boolean,
        val developmentIdentity: Boolean,
        val backgroundLocationNeeded: Boolean,
        /** Android's location setting is off where the receiver's network needs it ([locationOff]). */
        val locationOff: Boolean = false,
        val missingNearby: List<String> = emptyList(),
        val missingLocation: List<String> = emptyList(),
        val missingNotifications: List<String> = emptyList(),
        val missingMicrophone: List<String> = emptyList(),
    ) {
        /** The message for this kind of device: [car]'s key (ending in `.car`), or [tv]'s (`.tv`). */
        fun pick(car: String, tv: String): String = if (this.tv) tv else car
    }

    /** Everything the model comes from. */
    data class Inputs(
        val status: ReceiverStatus,
        val pairing: PairingStatus?,
        val phones: List<KnownPhone>,
        /** Names Android has for bonded devices, by upper-case address. */
        val bondedNames: Map<String, String>,
        val settings: Settings,
        /** The CarPlay picture size worked out for this screen (Rust's display mode). */
        val automaticSize: Size?,
        val device: Device,
        /** `SystemClock.elapsedRealtime()`. */
        val now: Long,
        /** The Wi-Fi Direct network the iPhone is sent to, while there is one. */
        val wifiName: String? = null,
        val wifiPassphrase: String? = null,
        /** Paired phones the receiver no longer calls ([DialGuard]), by upper-case address. */
        val heldPhones: Set<String> = emptySet(),
        /** What the Language setting's Automatic stands for ([AppLanguage.systemLocale]). */
        val systemLocale: String? = null,
    )
}
