package rs.carplay.receiver

import android.graphics.Bitmap
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import org.json.JSONObject

/** How far the receiver has come. */
enum class Run { STOPPED, STARTING, RUNNING, STOPPING }

/** One platform piece (Wi-Fi, Bluetooth): ready with a description, or not, with the reason. */
data class Part(val ok: Boolean, val text: String)

data class ReceiverStatus(
    val run: Run = Run.STOPPED,
    /** From Rust: `waiting`, `bluetooth`, `joining`, `connected`. */
    val phase: String = "waiting",
    val phone: String? = null,
    /** The phone's Bluetooth address, once known. */
    val address: String? = null,
    /** Phases `bluetooth` and `joining`: the phone was not a known one, so it has just paired. */
    val newPhone: Boolean = false,
    /** `SystemClock.elapsedRealtime()` when the phone was sent to Wi-Fi (phase `joining`). */
    val joiningSince: Long? = null,
    /** A Bluetooth pairing code the user must confirm, while pairing. */
    val pairingCode: String? = null,
    /** The last pairing ended without a bond ([Bonding.failure]), until another starts or succeeds. */
    val pairingFailure: Bonding.Failure? = null,
    val wifi: Part? = null,
    val bluetooth: Part? = null,
    val bonjour: Part? = null,
    /** Why the receiver could not start or stopped. */
    val error: String? = null,
    /** The phone's video is configured (the CarPlay screen has something to show). */
    val video: Boolean = false,
    /** The user opened the host app on the phone: Android is showing. */
    val hostScreen: Boolean = false,
    /** The home network's name, in shared-network mode. */
    val sharedNetwork: String? = null,
    /** The receiver's own Wi-Fi network (Wi-Fi Direct) and its password, while it has one. */
    val ownNetwork: String? = null,
    val ownPassphrase: String? = null,
    /**
     * In shared-network mode: the iPhone was sent to the network but never connected, or no
     * network can be handed to it, until it connects or (for the second) its Bluetooth link ends.
     */
    val networkProblem: NetworkProblem? = null,
    /** In shared-network mode: the network the iPhone last shared, when CarPlay cannot use it. */
    val phoneSharedUnusable: String? = null,
    /**
     * In shared-network mode: asking the iPhone for its Wi-Fi network, and what came of it, as
     * Rust names it (`Event::PhoneWifi`): `asked`, `answered`, `declined`, `timedOut`, `unavailable`.
     */
    val phoneWifi: String? = null,
    /** In shared-network mode: the iPhone did not share what is missing; ask the user once. */
    val askHomeNetwork: Boolean = false,
)

/** A shared-network problem, as Rust reports it (`Event::NetworkProblem`). */
data class NetworkProblem(
    /** The technical reason, for Details. */
    val message: String,
    /** The iPhone was sent to the network and did not connect over it; false: no network can be handed to it. */
    val noConnection: Boolean,
)

/** A phone that bonded while pairing. */
data class FoundPhone(val address: String, val name: String, val bonded: Boolean)

/** An iPhone the receiver knows (`Native.knownPhones`): most recent first. */
data class KnownPhone(val address: String, val name: String?, val carplayKey: Boolean)

/** Pairing a new iPhone (see [PhonePairing]), as the screens show it. */
data class PairingStatus(
    val open: Boolean,
    /** `SystemClock.elapsedRealtime()` when the window closes by itself. */
    val deadline: Long = 0,
    /** What iPhones list this device as in Bluetooth, if known. */
    val shownName: String? = null,
    /** Android refused the receiver name, so the device keeps its own. */
    val renameRefused: Boolean = false,
    /** The device took the receiver name for the window (it gets its own back afterwards). */
    val renamed: Boolean = false,
    /** The phone that bonded in the window. */
    val phone: FoundPhone? = null,
    /** [phone] is bonded; the window waits for it to talk iAP2. */
    val bonded: Boolean = false,
    /** How the window closed, once it has. */
    val ended: PairingWindow.Closed? = null,
    /** Why pairing cannot start at all (no Bluetooth, Bluetooth off); the window stays closed. */
    val unavailable: String? = null,
)

/** Process-wide state the service writes and the screens read. */
object AppState {
    private val _status = MutableStateFlow(ReceiverStatus())
    val status: StateFlow<ReceiverStatus> = _status.asStateFlow()

    private val _metadata = MutableStateFlow<JSONObject?>(null)
    val metadata: StateFlow<JSONObject?> = _metadata.asStateFlow()

    private val _artwork = MutableStateFlow<Bitmap?>(null)
    val artwork: StateFlow<Bitmap?> = _artwork.asStateFlow()

    fun setArtwork(bitmap: Bitmap?) {
        _artwork.value = bitmap
    }

    private const val LOG_LINES = 400
    private val _log = MutableStateFlow<List<String>>(emptyList())
    val log: StateFlow<List<String>> = _log.asStateFlow()

    fun update(change: (ReceiverStatus) -> ReceiverStatus) = _status.update(change)

    private val _pairing = MutableStateFlow<PairingStatus?>(null)
    val pairing: StateFlow<PairingStatus?> = _pairing.asStateFlow()

    fun updatePairing(change: (PairingStatus?) -> PairingStatus?) = _pairing.update(change)

    private val _phones = MutableStateFlow<List<KnownPhone>>(emptyList())
    val phones: StateFlow<List<KnownPhone>> = _phones.asStateFlow()

    /** Reads the known iPhones again (after a `phones` event, a status change or Forget). */
    fun refreshPhones(stateDir: String) {
        val json = runCatching { JSONObject(Native.knownPhones(stateDir)) }.getOrNull() ?: return
        val list = json.optJSONArray("phones") ?: return
        _phones.value = (0 until list.length()).map { i ->
            val p = list.getJSONObject(i)
            KnownPhone(
                address = p.optString("bluetoothAddress").uppercase(),
                name = if (p.isNull("name")) null else p.optString("name").ifEmpty { null },
                carplayKey = p.optBoolean("carplayKey"),
            )
        }
    }

    private val _held = MutableStateFlow<Set<String>>(emptySet())

    /** Paired phones the receiver no longer calls ([DialGuard]): their pairing is gone on the phone. */
    val held: StateFlow<Set<String>> = _held.asStateFlow()

    fun setHeld(addresses: Set<String>) {
        _held.value = addresses.map { it.uppercase() }.toSet()
    }

    fun setMetadata(json: JSONObject?) {
        _metadata.value = json
    }

    fun log(line: String) {
        _log.update { (it + line).takeLast(LOG_LINES) }
    }

    fun clearLog() {
        _log.value = emptyList()
    }
}
