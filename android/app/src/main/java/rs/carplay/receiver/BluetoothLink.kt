package rs.carplay.receiver

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothClass
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothManager
import android.bluetooth.BluetoothServerSocket
import android.bluetooth.BluetoothSocket
import android.content.Context
import android.os.SystemClock
import android.util.Log
import java.io.IOException
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * iAP2 over Bluetooth RFCOMM: a server with the accessory's iAP2 service record, and outgoing
 * connections to iPhones that paired before. Bytes are pumped to and from Rust; Rust runs the
 * iAP2 accessory. Pairing is [PhonePairing]'s, with the system's dialog showing the code.
 * Phones whose call made Android ask to pair again are not called ([DialGuard]).
 */
@SuppressLint("MissingPermission")
class BluetoothLink(
    context: Context,
    private val guard: DialGuard,
    /**
     * A phone is pairing with this device ([Bonding.busy]): no call starts, so the radio does not
     * page another phone (or the same one, over an old bond) in the middle of it.
     */
    private val paused: () -> Boolean = { false },
) {
    private val adapter: BluetoothAdapter? = context.getSystemService(BluetoothManager::class.java)?.adapter
    private var server: BluetoothServerSocket? = null
    private val running = AtomicBoolean(false)
    private val dialing = AtomicBoolean(false)
    private val nextConn = AtomicLong(1)
    private val links = ConcurrentHashMap<Long, Link>()

    /** Held while a connection is registered and while [stop] marks the link stopped. */
    private val lock = Any()

    private class Link(val socket: BluetoothSocket, val address: String) {
        val writes = LinkedBlockingQueue<ByteArray>()
        val closed = AtomicBoolean(false)
    }

    /** Why Bluetooth cannot be used, or null. */
    fun problem(): String? = when {
        adapter == null -> "This device has no Bluetooth"
        !adapter.isEnabled -> "Bluetooth is off"
        else -> null
    }

    /**
     * This device's Bluetooth address as Android reports it: the real one on privileged or
     * platform-signed images, `02:00:00:00:00:00` to normal apps (see [BluetoothAddresses.usable]).
     */
    fun address(): String? = runCatching { adapter?.address }.getOrNull()

    /** Starts the RFCOMM server. Throws with a reason. */
    fun start() {
        val adapter = adapter ?: throw IOException("This device has no Bluetooth")
        if (!adapter.isEnabled) throw IOException("Bluetooth is off")
        val socket = adapter.listenUsingRfcommWithServiceRecord(SERVICE_NAME, ACCESSORY_UUID)
        server = socket
        running.set(true)
        Thread({ acceptLoop(socket) }, "bt-accept").start()
    }

    fun stop() {
        synchronized(lock) { running.set(false) }
        runCatching { server?.close() }
        server = null
        links.keys.toList().forEach { close(it) }
    }

    private fun acceptLoop(socket: BluetoothServerSocket) {
        while (running.get()) {
            val client = try {
                socket.accept()
            } catch (e: IOException) {
                if (running.get()) Log.w(TAG, "accept ended", e)
                return
            }
            Log.i(TAG, "iAP2 connection from ${client.remoteDevice.address}")
            // It holds the pairing after all: it may be called again.
            if (guard.clear(client.remoteDevice.address)) {
                Log.i(TAG, "${client.remoteDevice.address} may be called again")
                AppState.setHeld(guard.held)
            }
            register(client)
        }
    }

    /**
     * Hands a connected socket to Rust; false (and closed) if the link stopped meanwhile: a call
     * or an accept that completed after [stop] would otherwise stay open with no one serving it.
     */
    private fun register(socket: BluetoothSocket): Boolean {
        val conn: Long
        val link: Link
        synchronized(lock) {
            if (!running.get()) {
                runCatching { socket.close() }
                return false
            }
            conn = nextConn.getAndIncrement()
            link = Link(socket, socket.remoteDevice.address.uppercase())
            links[conn] = link
            Native.bluetoothOpened(conn, link.address)
        }
        Thread({ readLoop(conn, link) }, "bt-read-$conn").start()
        Thread({ writeLoop(conn, link) }, "bt-write-$conn").start()
        return true
    }

    private fun readLoop(conn: Long, link: Link) {
        val buffer = ByteArray(4096)
        try {
            val input = link.socket.inputStream
            while (true) {
                val n = input.read(buffer)
                if (n < 0) break
                if (n > 0) Native.bluetoothData(conn, buffer, n)
            }
        } catch (_: IOException) {
            // Closed by either side.
        }
        close(conn)
    }

    private fun writeLoop(conn: Long, link: Link) {
        try {
            val output = link.socket.outputStream
            while (!link.closed.get()) {
                val data = link.writes.take()
                if (data.isEmpty()) break
                output.write(data)
                output.flush()
            }
        } catch (_: IOException) {
            close(conn)
        } catch (_: InterruptedException) {
            // Closing.
        }
    }

    /** Queues bytes for a connection (called from Rust's thread; never blocks). */
    fun write(conn: Long, data: ByteArray) {
        links[conn]?.writes?.offer(data)
    }

    fun close(conn: Long) {
        val link = links.remove(conn) ?: return
        if (link.closed.getAndSet(true)) return
        link.writes.offer(ByteArray(0))
        runCatching { link.socket.close() }
        Native.bluetoothClosed(conn)
        Log.i(TAG, "iAP2 connection $conn to ${link.address} closed")
    }

    /** Closes every connection to a phone (it asked to drop Bluetooth). */
    fun closePeer(address: String) {
        links.filterValues { it.address.equals(address, ignoreCase = true) }.keys.forEach { close(it) }
    }

    /**
     * Dials known iPhones (most recent first), then other bonded phones, on the iPhone's own iAP2
     * service, until one answers. One dial at a time, none while a phone is pairing ([paused]).
     */
    fun dial(addresses: List<String>) {
        val adapter = adapter ?: return
        if (!adapter.isEnabled || links.isNotEmpty()) return
        if (paused()) {
            Log.i(TAG, "a phone is pairing; not calling paired phones now")
            return
        }
        if (!dialing.compareAndSet(false, true)) return
        Thread({
            try {
                val bonded = runCatching { adapter.bondedDevices.toList() }.getOrDefault(emptyList())
                val phones = bonded.filter { it.bluetoothClass?.majorDeviceClass == BluetoothClass.Device.Major.PHONE }
                val ordered = (
                    addresses.map { it.uppercase() }.distinct().filter { a -> bonded.any { it.address.equals(a, true) } } +
                        phones.map { it.address.uppercase() }.filter { it !in addresses.map(String::uppercase) }
                    ).filter(guard::allowed)
                for (address in ordered) {
                    if (!running.get() || links.isNotEmpty()) break
                    if (paused()) {
                        Log.i(TAG, "a phone is pairing; calls to paired phones wait")
                        break
                    }
                    val device: BluetoothDevice = adapter.getRemoteDevice(address)
                    val socket = try {
                        device.createRfcommSocketToServiceRecord(PHONE_UUID)
                    } catch (e: IOException) {
                        Log.d(TAG, "no socket for $address", e)
                        continue
                    }
                    guard.dialStarted(address)
                    try {
                        runCatching { adapter.cancelDiscovery() }
                        socket.connect()
                        if (register(socket)) Log.i(TAG, "reached iPhone $address over Bluetooth")
                        break
                    } catch (e: IOException) {
                        Log.d(TAG, "iPhone $address not reachable: ${e.message}")
                        runCatching { socket.close() }
                    } finally {
                        guard.dialEnded(address, SystemClock.elapsedRealtime())
                    }
                }
            } catch (e: SecurityException) {
                Log.w(TAG, "dial not permitted", e)
            } finally {
                dialing.set(false)
            }
        }, "bt-dial").start()
    }

    companion object {
        private const val TAG = "carplay-bt"

        /** Name of the accessory's service record, as the Linux receiver and car head units use. */
        const val SERVICE_NAME = "Wireless iAP"

        /** The accessory's iAP2 service (what the iPhone looks for after pairing). */
        val ACCESSORY_UUID: UUID = UUID.fromString("00000000-deca-fade-deca-deafdecacaff")

        /** The iPhone's own iAP2 service (what the receiver dials to reconnect). */
        val PHONE_UUID: UUID = UUID.fromString("00000000-deca-fade-deca-deafdecacafe")
    }
}
