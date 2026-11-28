package rs.carplay.receiver

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class HomeModelTest {
    private val settings = Settings(
        name = "Car", wifiName = "DIRECT-ab-Car", wifiPassphrase = "secret123", wifiMode = Settings.WIFI_DIRECT,
        homeWifiName = "", homeWifiPassphrase = "", homeWifiPassphraseSkipped = false, homeWifiPassphraseSsid = "",
        homeWifiPassphraseFromPhone = false, homeWifiNameFromPhone = false, overrideSize = false, overrideWidth = 1280,
        overrideHeight = 720, inputMode = Settings.INPUT_TOUCH, knobLayout = Settings.LAYOUT_ROTATE, verboseLog = false,
    )
    private val device = HomeModel.Device(
        tv = false, dark = true, bluetoothPresent = true, bluetoothOn = true, overlayAllowed = true,
        developmentIdentity = false, backgroundLocationNeeded = false,
    )
    private val running = ReceiverStatus(run = Run.RUNNING, wifi = Part(true, "ok"), bluetooth = Part(true, "Ready"))

    private fun inputs(
        status: ReceiverStatus = running,
        pairing: PairingStatus? = null,
        device: HomeModel.Device = this.device,
        now: Long = 1_000_000,
        phones: List<KnownPhone> = emptyList(),
        held: Set<String> = emptySet(),
    ) = HomeModel.Inputs(
        status = status, pairing = pairing, phones = phones, bondedNames = mapOf("AA:BB:CC:DD:EE:02" to "Work iPhone"),
        settings = settings, automaticSize = HomeModel.Size(1024, 600), device = device, now = now,
        wifiName = "DIRECT-ab-Car", wifiPassphrase = "secret123", heldPhones = held,
    )

    @Test
    fun quitIsOfferedOnEveryDevice() {
        assertTrue(HomeModel.build(inputs()).canQuit)
        assertTrue(HomeModel.build(inputs(device = device.copy(tv = true))).canQuit)
    }

    @Test
    fun aPhoneThatLostItsPairingAsksToPairAgain() {
        assertTrue(HomeModel.build(inputs()).findings.none { it.id == "pair-again" })
        val phones = listOf(KnownPhone("AA:BB:CC:DD:EE:01", "Anna’s iPhone", carplayKey = true))
        val one = HomeModel.build(inputs(phones = phones, held = setOf("AA:BB:CC:DD:EE:01"))).findings.single { it.id == "pair-again" }
        assertEquals(Message("android.finding.pair-again.title", "phone" to "Anna’s iPhone"), one.title)
        assertEquals(Message("android.finding.pair-again.detail.car", "count" to 1), one.detail)
        assertNull(one.fix)
        assertEquals("AA:BB:CC:DD:EE:01", one.technical)
        // A phone the receiver never knew goes by Android's name for it.
        val bonded = HomeModel.build(inputs(held = setOf("AA:BB:CC:DD:EE:02"))).findings.single { it.id == "pair-again" }
        assertEquals(Message("android.finding.pair-again.title", "phone" to "Work iPhone"), bonded.title)
        val two = HomeModel.build(inputs(phones = phones, held = setOf("AA:BB:CC:DD:EE:01", "AA:BB:CC:DD:EE:02")))
        val counted = two.findings.single { it.id == "pair-again" }
        assertEquals(Message("android.finding.pair-again.title-count", "count" to 2), counted.title)
        // The detail says "these iPhones" for more than one.
        assertEquals(Message("android.finding.pair-again.detail.car", "count" to 2), counted.detail)
        // The count goes to Rust as a number, which picks the plural form.
        assertEquals("{\"key\":\"android.finding.pair-again.title-count\",\"args\":{\"count\":2}}", counted.title.json())
    }

    @Test
    fun theConnectionFollowsTheReceiver() {
        fun connection(status: ReceiverStatus, pairing: PairingStatus? = null) = HomeModel.build(inputs(status, pairing)).connection
        assertEquals(HomeModel.Connection.Starting(Message("status.starting")), connection(ReceiverStatus(run = Run.STARTING)))
        assertEquals(HomeModel.Connection.Idle, connection(running))
        assertEquals(
            HomeModel.Connection.Pairing(160),
            connection(running, PairingStatus(open = true, deadline = 1_000_000 + 159_500)),
        )
        assertEquals(HomeModel.Connection.PairingCode("123456"), connection(running.copy(pairingCode = "123456")))
        // A known phone reconnecting, and one that has just paired (the pairing guide's last step).
        assertEquals(HomeModel.Connection.Connecting("Anna"), connection(running.copy(phase = "bluetooth", phone = "Anna")))
        val paired = running.copy(phase = "joining", phone = "Anna", newPhone = true)
        assertEquals(HomeModel.Connection.Connecting("Anna", justPaired = true), connection(paired))
        assertTrue(
            HomeModel.build(inputs(paired)).json()
                .contains("\"connection\":{\"state\":\"connecting\",\"phone\":\"Anna\",\"justPaired\":true}"),
        )
        // No picture yet: it appears by itself.
        assertEquals(
            HomeModel.Connection.CarPlay("Anna", inFront = true),
            connection(running.copy(phase = "connected", phone = "Anna")),
        )
        assertEquals(
            HomeModel.Connection.CarPlay("iPhone", inFront = false),
            connection(running.copy(phase = "connected", video = true)),
        )
    }

    @Test
    fun theScreenGivenToAndroidOffersBackToCarPlay() {
        fun connection(status: ReceiverStatus) = HomeModel.build(inputs(status)).connection
        val connected = running.copy(phase = "connected", phone = "Anna", video = true)
        // The dock's Android icon (or Back held): the home screen says CarPlay is running and
        // offers Back to CarPlay, as on Linux.
        assertEquals(HomeModel.Connection.CarPlay("Anna", inFront = false), connection(connected.copy(hostScreen = true)))
        // The phone then tore its picture down (screen TEARDOWN): still running, not "Starting
        // CarPlay", which is what the home screen showed before.
        val pictureGone = connected.copy(hostScreen = true, video = false)
        assertEquals(HomeModel.Connection.CarPlay("Anna", inFront = false), connection(pictureGone))
        assertTrue(HomeModel.build(inputs(pictureGone)).json().contains("\"connection\":{\"state\":\"carPlay\",\"phone\":\"Anna\",\"inFront\":false}"))
        // Back to CarPlay: the phone has the screen again and its picture is on the way.
        assertEquals(HomeModel.Connection.CarPlay("Anna", inFront = true), connection(pictureGone.copy(hostScreen = false)))
        // The connected iPhone stays listed as connected throughout.
        val phones = listOf(KnownPhone("AA:BB:CC:DD:EE:01", "Anna", carplayKey = true))
        val listed = HomeModel.build(inputs(pictureGone.copy(address = "AA:BB:CC:DD:EE:01"), phones = phones)).phones
        assertTrue(listed.single().connected)
    }

    @Test
    fun stoppedIsAProblemThatFixStarts() {
        val model = HomeModel.build(inputs(ReceiverStatus(run = Run.STOPPED, error = "boom")))
        assertEquals(HomeModel.Connection.Starting(Message("status.not-running")), model.connection)
        val stopped = model.findings.first()
        assertEquals("stopped", stopped.id)
        assertEquals(Message("android.finding.stopped.detail-error"), stopped.detail)
        assertEquals(HomeModel.Fix.RESTART, stopped.fix)
        assertEquals("boom", stopped.technical)
        // Stopped without an error too (the user pressed Stop, or the first start waits for
        // Android's permission dialog): never without a problem, which carplay-ui would show
        // as a start under way ("One moment, please.").
        val idle = HomeModel.build(inputs(ReceiverStatus(run = Run.STOPPED)))
        assertEquals("stopped", idle.findings.first().id)
        assertEquals(HomeModel.Fix.RESTART, idle.findings.first().fix)
    }

    @Test
    fun phonesShowTheirNamesAndTheConnectedOneFirst() {
        val phones = listOf(
            KnownPhone("AA:BB:CC:DD:EE:01", "Anna", carplayKey = true),
            KnownPhone("AA:BB:CC:DD:EE:02", null, carplayKey = false),
        )
        val status = running.copy(phase = "connected", phone = "Work", address = "aa:bb:cc:dd:ee:02", video = true)
        val model = HomeModel.build(inputs(status, phones = phones))
        assertEquals(listOf("Work iPhone", "Anna"), model.phones.map { it.name })
        assertTrue(model.phones[0].connected)
        assertFalse(model.phones[1].connected)
        assertTrue(model.phones[1].carplayKey)
    }

    @Test
    fun missingPermissionsAndSwitchesBecomeFixes() {
        val d = device.copy(
            bluetoothOn = false,
            overlayAllowed = false,
            missingNearby = listOf("android.permission.BLUETOOTH_CONNECT"),
            missingMicrophone = listOf("android.permission.RECORD_AUDIO"),
        )
        val model = HomeModel.build(inputs(device = d))
        assertEquals(listOf("nearby", "microphone", "overlay"), model.findings.map { it.id })
        assertEquals(
            listOf(HomeModel.Fix.PERMISSIONS, HomeModel.Fix.PERMISSIONS, HomeModel.Fix.OVERLAY),
            model.findings.map { it.fix },
        )
        assertFalse("pairing needs Bluetooth", model.bluetooth)
        // With the permission, Bluetooth off is the problem.
        val off = HomeModel.build(inputs(device = device.copy(bluetoothOn = false)))
        assertEquals(HomeModel.Fix.BLUETOOTH_ON, off.findings.single().fix)
        assertNull(HomeModel.build(inputs()).findings.firstOrNull())
    }

    @Test
    fun locationTurnedOffIsAProblemWhereTheNetworkNeedsIt() {
        // Android 10 to 12 refuse a Wi-Fi Direct group with the location setting off, whatever
        // the permission; 13 and later, and home-network mode, do not need it.
        assertTrue(HomeModel.locationOff(29, Settings.WIFI_DIRECT, locationEnabled = false))
        assertTrue(HomeModel.locationOff(32, Settings.WIFI_DIRECT, locationEnabled = false))
        assertFalse(HomeModel.locationOff(32, Settings.WIFI_DIRECT, locationEnabled = true))
        assertFalse(HomeModel.locationOff(33, Settings.WIFI_DIRECT, locationEnabled = false))
        assertFalse(HomeModel.locationOff(31, Settings.WIFI_SHARED, locationEnabled = false))

        val failed = running.copy(wifi = Part(false, "Wi-Fi Direct group not created: internal error"))
        val model = HomeModel.build(inputs(status = failed, device = device.copy(locationOff = true)))
        val off = model.findings.single { it.id == "location-off" }
        assertEquals(Message("android.finding.location-off.title"), off.title)
        assertEquals(HomeModel.Fix.LOCATION_ON, off.fix)
        // Fix turns it on before it starts the network again.
        assertEquals(
            listOf(HomeModel.Fix.LOCATION_ON, HomeModel.Fix.RESTART),
            model.findings.mapNotNull { it.fix }.distinct().sorted(),
        )
        // The permission comes first: Android's dialog, then the setting.
        val both = device.copy(locationOff = true, missingLocation = listOf("android.permission.ACCESS_FINE_LOCATION"))
        assertEquals(listOf("location"), HomeModel.build(inputs(device = both)).findings.map { it.id })
    }

    @Test
    fun theWifiNameAndPasswordShowWhenTheIphoneDoesNotJoin() {
        val joining = running.copy(phase = "joining", joiningSince = 1_000_000)
        assertTrue(HomeModel.build(inputs(joining, now = 1_000_000 + 29_000)).findings.isEmpty())
        val help = HomeModel.build(inputs(joining, now = 1_000_000 + 30_000)).findings.single()
        assertEquals("wifi-join", help.id)
        assertEquals(
            Message("android.finding.wifi-join.detail", "network" to "DIRECT-ab-Car", "password" to "secret123"),
            help.detail,
        )
        assertNull(help.fix)
    }

    @Test
    fun namesGoIntoMessagesAsTheyAre() {
        // Rust shows a placeholder's value as it is, asterisks and all (`Text::render_rich`):
        // names are not marked up here.
        val failed = running.copy(pairingFailure = Bonding.Failure("AA:BB:CC:DD:EE:01", "*Anna*", 6))
        val pairing = HomeModel.build(inputs(failed).copy(settings = settings.copy(name = "My *Car")))
            .findings.single { it.id == "pairing-failed" }
        assertEquals(Message("android.finding.pairing-failed.title-named", "phone" to "*Anna*"), pairing.title)
        assertEquals(Message("android.finding.pairing-failed.detail.car", "name" to "My *Car"), pairing.detail)
        val unnamed = running.copy(pairingFailure = Bonding.Failure("AA:BB:CC:DD:EE:01", null, 6))
        assertEquals(
            Message("android.finding.pairing-failed.title"),
            HomeModel.build(inputs(unnamed)).findings.single { it.id == "pairing-failed" }.title,
        )
        val network = HomeModel.build(inputs(running.copy(networkProblem = NetworkProblem("no", noConnection = true), sharedNetwork = "Home*Net")))
            .findings.single { it.id == "network" }
        assertEquals(Message("android.finding.network.detail-network", "network" to "Home*Net"), network.detail)
        assertEquals(
            "{\"key\":\"android.finding.network.detail-network\",\"args\":{\"network\":\"Home*Net\"}}",
            network.detail.json(),
        )
    }

    @Test
    fun aTvIsCalledATv() {
        assertEquals("car", HomeModel.build(inputs()).deviceNoun)
        val tv = device.copy(tv = true)
        assertEquals("TV", HomeModel.build(inputs(device = tv)).deviceNoun)
        val shared = running.copy(networkProblem = NetworkProblem("no connection within 10 s", noConnection = true))
        val finding = HomeModel.build(inputs(shared, device = tv)).findings.single()
        assertEquals(Message("android.finding.network.detail.tv"), finding.detail)
        assertEquals(Message("android.finding.network.detail.car"), HomeModel.build(inputs(shared)).findings.single().detail)
    }

    /**
     * On a home network, an iPhone that named no network that can be used was never sent to one:
     * not "didn't join the network" but the Linux receiver's finding, with this app's dialog as
     * what to do. It goes when its Bluetooth link ends (Rust then sends no message).
     */
    @Test
    fun anIphoneLeftWithoutANetworkIsNotToldItDidNotJoinOne() {
        val none = running.copy(networkProblem = NetworkProblem("No Wi-Fi network to hand over", noConnection = false))
        val finding = HomeModel.build(inputs(none, device = device.copy(tv = true))).findings.single()
        assertEquals("shared-network-not-shared", finding.id)
        assertEquals(Message("finding.shared-network-not-shared.title"), finding.title)
        assertEquals(Message("android.finding.shared-network-not-shared.detail.tv"), finding.detail)
        assertEquals("No Wi-Fi network to hand over", finding.technical)
        assertNull(finding.fix)
        assertEquals(
            Message("android.finding.shared-network-not-shared.detail.car"),
            HomeModel.build(inputs(none)).findings.single().detail,
        )
        // It named a network CarPlay cannot use.
        val unusable = HomeModel.build(inputs(none.copy(phoneSharedUnusable = "Café"))).findings.single()
        assertEquals(Message("finding.shared-network-not-shared.title-unusable"), unusable.title)
        assertEquals(Message("finding.shared-network-not-shared.detail-unusable", "network" to "Café"), unusable.detail)
        // Sent to a network and not connected over it: that problem's words.
        val sent = running.copy(networkProblem = NetworkProblem("no connection within 10 s", noConnection = true), sharedNetwork = "Home")
        assertEquals(listOf("network"), HomeModel.build(inputs(sent)).findings.map { it.id })
        // The link ended: nothing is left.
        assertTrue(HomeModel.build(inputs(none.copy(networkProblem = null))).findings.isEmpty())
    }

    /** While the iPhone asks its user whether to share the network (Rust's outcome `asked`, not words). */
    @Test
    fun anIphoneAskingToShareItsNetworkSaysToAllowIt() {
        val asked = HomeModel.build(inputs(running.copy(phoneWifi = "asked"), device = device.copy(tv = true))).findings.single()
        assertEquals("phone-wifi", asked.id)
        assertEquals(Message("android.finding.phone-wifi.detail.tv"), asked.detail)
        for (outcome in listOf("answered", "declined", "timedOut", "unavailable")) {
            assertTrue(outcome, HomeModel.build(inputs(running.copy(phoneWifi = outcome))).findings.isEmpty())
        }
    }

    @Test
    fun pairingNamesWhatIphonesSeeWhenAndroidKeptItsOwnName() {
        val window = PairingStatus(open = true, deadline = 1_000_000 + 100_000)
        // Renamed for the window: the receiver name, which the screen shows anyway.
        assertNull(HomeModel.build(inputs(pairing = window.copy(shownName = "Car", renamed = true))).pairingName)
        // Android refused: the device's own name.
        val refused = window.copy(shownName = "Pixel Tablet", renameRefused = true)
        assertEquals("Pixel Tablet", HomeModel.build(inputs(pairing = refused)).pairingName)
        // Unknown, or the window closed.
        assertNull(HomeModel.build(inputs(pairing = window.copy(renameRefused = true))).pairingName)
        assertNull(HomeModel.build(inputs(pairing = refused.copy(open = false))).pairingName)
    }

    @Test
    fun theJsonIsWhatRustReads() {
        val model = HomeModel.build(inputs(running.copy(pairingCode = "123456"))).copy(receiverName = "Anna's \"Car\"")
        val json = model.json()
        assertTrue(json, json.startsWith("{\"receiverName\":\"Anna's \\\"Car\\\"\",\"connection\":{\"state\":\"pairingCode\",\"code\":\"123456\"}"))
        assertTrue(
            json,
            json.contains(
                "\"settings\":{\"name\":\"Anna's \\\"Car\\\"\",\"screen\":{\"width\":1024,\"height\":600}," +
                    "\"screenAutomatic\":true,\"language\":\"automatic\"}",
            ),
        )
        assertTrue(
            json,
            json.endsWith(
                "\"canQuit\":true,\"pairingWindowSecs\":180,\"platformSettings\":{\"key\":\"settings.platform.device-report\"}," +
                    "\"deviceNoun\":\"car\",\"pairingName\":null,\"confirmCodeHere\":true,\"systemLocale\":null}",
            ),
        )
        // The Language setting and the locale Automatic stands for.
        val french = HomeModel.build(inputs().copy(settings = settings.copy(language = "fr"), systemLocale = "ja-JP")).json()
        assertTrue(french, french.contains("\"language\":\"fr\"}") && french.endsWith("\"systemLocale\":\"ja-JP\"}"))
        assertEquals("\"a\\nb\\u0001\"", HomeModel.str("a\nb\u0001"))
    }

    @Test
    fun drivingSideAndFrameRateDecideThemselves() {
        assertTrue(Settings.rightHandDrive("GB"))
        assertTrue(Settings.rightHandDrive("jp"))
        assertFalse(Settings.rightHandDrive("US"))
        assertFalse(Settings.rightHandDrive(""))
        assertEquals(60, Settings.fps(60f))
        assertEquals(60, Settings.fps(59.94f))
        assertEquals(30, Settings.fps(30f))
    }
}
