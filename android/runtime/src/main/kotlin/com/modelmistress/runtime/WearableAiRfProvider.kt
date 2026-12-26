package com.modelmistress.runtime

import android.Manifest
import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothManager
import android.bluetooth.le.ScanCallback
import android.bluetooth.le.ScanResult
import android.bluetooth.le.ScanSettings
import android.content.Context
import android.content.pm.PackageManager
import android.net.wifi.ScanResult as WifiScanResult
import android.net.wifi.WifiManager
import android.os.Build
import com.modelmistress.core.json.Json
import java.io.BufferedReader
import java.io.InputStreamReader
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.ConcurrentHashMap

/**
 * Android runtime provider for Misty's strictly passive/defensive Wi-Fi & BLE (AetherScan)
 * and WearableAI Cluster Mesh tools.
 *
 * Combines:
 * 1. Local Android passive Wi-Fi scan results + bonded Bluetooth devices + bounded passive BLE sweep.
 * 2. WearableAI Desktop AetherScan Bridge HTTP endpoints (:7896 /api/v1/topology, /alerts, /channels).
 * 3. WearableAI Cluster Mesh Router HTTP endpoints (:7897 /api/v1/mesh/nodes, /api/v1/mesh/route).
 */
class WearableAiRfProvider(
    private val context: Context,
    private val settings: RuntimeSettings,
) {
    private data class BleSeen(val address: String, val name: String?, val rssi: Int, val uuids: List<String>)

    @Volatile
    private var lastBle: List<BleSeen> = emptyList()

    /** Strictly passive Wi-Fi + BLE scan from local phone radios + Desktop AetherScan Bridge. */
    fun scanWifiBle(mode: String = "all"): String {
        val wantWifi = mode == "all" || mode == "wifi"
        val wantBle = mode == "all" || mode == "ble"
        val sb = StringBuilder()
        sb.appendLine("Passive RF Scan (mode=$mode, strictly defensive/read-only):")

        if (wantWifi) {
            val wifiLines = scanLocalWifi()
            sb.appendLine("-- Local Phone Wi-Fi --")
            sb.appendLine(wifiLines)
        }
        if (wantBle) {
            val bleLines = scanLocalBle()
            sb.appendLine("-- Local Phone Bluetooth / BLE --")
            sb.appendLine(bleLines)
        }

        val bridgeTopo = httpGet("${settings.aetherBridgeUrl}/api/v1/topology")
        if (bridgeTopo != null) {
            sb.appendLine("-- AetherScan Bridge (${settings.aetherBridgeUrl}) --")
            sb.appendLine(summarizeTopologyJson(bridgeTopo, null))
        } else {
            sb.appendLine("-- AetherScan Bridge (${settings.aetherBridgeUrl}): offline/unreachable (using local phone radios) --")
        }
        return sb.toString().trim()
    }

    /** Summarizes AetherScan topology, channel congestion, and defensive posture alerts, merged with local radios. */
    fun getRfSummary(query: String? = null): String {
        val sb = StringBuilder()
        val q = query?.trim()?.lowercase()?.takeIf { it.isNotEmpty() }
        val base = settings.aetherBridgeUrl
        val topo = httpGet("$base/api/v1/topology")
        val alerts = httpGet("$base/api/v1/alerts")
        val channels = httpGet("$base/api/v1/channels")

        if (topo != null || alerts != null || channels != null) {
            sb.appendLine("AetherScan Bridge ($base) LIVE:")
            if (topo != null && (q == null || q != "alerts")) {
                sb.appendLine(summarizeTopologyJson(topo, q))
            }
            if (channels != null && (q == null || q.contains("chan") || q.contains("cong") || q.contains("wifi"))) {
                sb.appendLine("Channels: " + channels.take(650))
            }
            if (alerts != null && (q == null || q.contains("alert") || q.contains("risk") || q.contains("open") || q.contains("evil") || q.contains("track"))) {
                sb.appendLine("Posture Alerts: " + alerts.take(650))
            }
        } else {
            sb.appendLine("AetherScan Bridge ($base) unreachable; reporting local phone passive scan:")
        }

        val localWifi = scanLocalWifi(q)
        sb.appendLine("Phone Passive Wi-Fi: $localWifi")
        val localBle = formatBondedAndCachedBle(q)
        sb.appendLine("Phone Bluetooth/BLE: $localBle")
        return sb.toString().trim()
    }

    /** Queries WearableAI Cluster Mesh Router (:7897) for paired devices and active routes. */
    fun getClusterNodesStatus(): String {
        val base = settings.meshRouterUrl
        val nodesJson = httpGet("$base/api/v1/mesh/nodes")
        if (nodesJson == null) {
            return "WearableAI Cluster Mesh Router ($base) is currently unreachable from this phone. Check that WearableAI Desktop is running on LAN host ${settings.wearableHubHost}."
        }
        return "WearableAI Cluster Mesh ($base):\n" + nodesJson.take(1800)
    }

    /** Routes a read-only telemetry/status query to a paired Wio Terminal or ARP-2040 via Mesh Router (:7897). */
    fun queryWearableDevice(targetDeviceId: String, op: String): String {
        val base = settings.meshRouterUrl
        val body = Json.write(
            mapOf(
                "target_device_id" to targetDeviceId,
                "op" to op,
                "payload" to emptyMap<String, Any>(),
                "source_node_id" to "phone-redmi-misty",
                "hop_count" to 0,
            ),
        )
        val resp = httpPost("$base/api/v1/mesh/route", body)
            ?: return "Could not reach Mesh Router at $base to query $targetDeviceId ($op)."
        return "Mesh route ($targetDeviceId / $op): " + resp.take(1400)
    }

    /** Routes a pet speak message to a paired Wio Terminal or ARP-2040 via Mesh Router (:7897). */
    fun sendPetSpeak(targetDeviceId: String, text: String): String {
        val base = settings.meshRouterUrl
        val body = Json.write(
            mapOf(
                "target_device_id" to targetDeviceId,
                "op" to "speak",
                "payload" to mapOf("text" to text),
                "source_node_id" to "phone-redmi-misty",
                "hop_count" to 0,
            ),
        )
        val resp = httpPost("$base/api/v1/mesh/route", body)
            ?: return "Could not reach Mesh Router at $base to speak to $targetDeviceId."
        return "Mesh speak ($targetDeviceId): " + resp.take(1000)
    }

    @SuppressLint("MissingPermission")
    private fun scanLocalWifi(filter: String? = null): String {
        if (!hasPermission(Manifest.permission.ACCESS_WIFI_STATE) ||
            (!hasPermission(Manifest.permission.ACCESS_FINE_LOCATION) && !hasPermission(Manifest.permission.ACCESS_COARSE_LOCATION))
        ) {
            return "Location/Wi-Fi permission not granted in Android Settings (bridge data still available when on LAN)."
        }
        val wm = context.applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            ?: return "WifiManager unavailable."
        @Suppress("DEPRECATION")
        runCatching { wm.startScan() }
        val results: List<WifiScanResult> = runCatching { wm.scanResults.orEmpty() }.getOrDefault(emptyList())
        if (results.isEmpty()) return "0 APs in passive cache."
        val filtered = results
            .sortedByDescending { it.level }
            .filter { ap ->
                if (filter == null) true else {
                    val ssid = ssidOf(ap).lowercase()
                    val bssid = ap.BSSID.orEmpty().lowercase()
                    val caps = ap.capabilities.orEmpty().lowercase()
                    val ch = freqToChannel(ap.frequency).toString()
                    ssid.contains(filter) || bssid.contains(filter) || caps.contains(filter) || ch == filter
                }
            }
        val openCount = filtered.count { isOpenSecurity(it.capabilities) }
        val top = filtered.take(14).joinToString("; ") { ap ->
            val ssid = ssidOf(ap).ifBlank { "<hidden>" }
            val ch = freqToChannel(ap.frequency)
            val sec = securityLabel(ap.capabilities)
            "$ssid [${ap.BSSID}] ch$ch ${ap.level}dBm $sec"
        }
        return "${filtered.size} APs (open=$openCount): $top"
    }

    @SuppressLint("MissingPermission")
    private fun scanLocalBle(): String {
        val btMgr = context.getSystemService(Context.BLUETOOTH_SERVICE) as? BluetoothManager
        val adapter: BluetoothAdapter = btMgr?.adapter ?: return "Bluetooth adapter unavailable."
        if (!adapter.isEnabled) return "Bluetooth is turned off."
        val canScan = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            hasPermission(Manifest.permission.BLUETOOTH_SCAN)
        } else {
            hasPermission(Manifest.permission.ACCESS_FINE_LOCATION)
        }
        if (canScan) {
            val scanner = adapter.bluetoothLeScanner
            if (scanner != null) {
                val found = ConcurrentHashMap<String, BleSeen>()
                val cb = object : ScanCallback() {
                    override fun onScanResult(callbackType: Int, result: ScanResult) {
                        val addr = result.device?.address ?: return
                        val name = result.scanRecord?.deviceName ?: runCatching { result.device?.name }.getOrNull()
                        val uuids = result.scanRecord?.serviceUuids?.map { it.uuid.toString().take(8) }.orEmpty()
                        found[addr] = BleSeen(addr, name, result.rssi, uuids)
                    }
                }
                val scanSettings = ScanSettings.Builder()
                    .setScanMode(ScanSettings.SCAN_MODE_LOW_LATENCY)
                    .build()
                runCatching {
                    scanner.startScan(null, scanSettings, cb)
                    Thread.sleep(2000)
                    scanner.stopScan(cb)
                }
                if (found.isNotEmpty()) {
                    lastBle = found.values.sortedByDescending { it.rssi }
                }
            }
        }
        return formatBondedAndCachedBle(null)
    }

    @SuppressLint("MissingPermission")
    private fun formatBondedAndCachedBle(filter: String?): String {
        val btMgr = context.getSystemService(Context.BLUETOOTH_SERVICE) as? BluetoothManager
        val adapter = btMgr?.adapter
        val canConnect = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            hasPermission(Manifest.permission.BLUETOOTH_CONNECT)
        } else {
            true
        }
        val bonded = if (adapter != null && adapter.isEnabled && canConnect) {
            runCatching { adapter.bondedDevices.orEmpty() }.getOrDefault(emptySet())
                .map { d -> "${d.name ?: "Unnamed"} [${d.address}]" }
                .filter { filter == null || it.lowercase().contains(filter) }
        } else {
            emptyList()
        }
        val ble = lastBle
            .filter { b ->
                filter == null ||
                    b.address.lowercase().contains(filter) ||
                    (b.name?.lowercase()?.contains(filter) == true)
            }
            .take(12)
            .map { b -> "${b.name ?: "BLE"} [${b.address}] ${b.rssi}dBm" }
        return "paired(${bonded.size}): ${bonded.take(8).joinToString(", ").ifEmpty { "none/no-perm" }} | " +
            "ble_seen(${ble.size}): ${ble.joinToString("; ").ifEmpty { "none yet (run rf_scan_wifi_ble)" }}"
    }

    private fun summarizeTopologyJson(rawJson: String, filter: String?): String {
        val trimmed = rawJson.trim()
        if (trimmed.isEmpty() || trimmed == "[]") return "0 nodes in AetherScan bridge topology."
        if (filter == null) return "Topology JSON: " + trimmed.take(1000)
        val matchingLines = trimmed.split("},{").filter { it.lowercase().contains(filter) }
        return if (matchingLines.isEmpty()) {
            "No bridge topology entries matched '$filter'."
        } else {
            "Matched ${matchingLines.size} entries: " + matchingLines.take(6).joinToString(" | ").take(950)
        }
    }

    private fun httpGet(urlStr: String): String? = runCatching {
        val conn = (URL(urlStr).openConnection() as HttpURLConnection).apply {
            requestMethod = "GET"
            connectTimeout = HTTP_TIMEOUT_MS
            readTimeout = HTTP_TIMEOUT_MS
        }
        try {
            if (conn.responseCode !in 200..299) return null
            BufferedReader(InputStreamReader(conn.inputStream)).use { it.readText() }
        } finally {
            conn.disconnect()
        }
    }.getOrNull()

    private fun httpPost(urlStr: String, jsonBody: String): String? = runCatching {
        val conn = (URL(urlStr).openConnection() as HttpURLConnection).apply {
            requestMethod = "POST"
            doOutput = true
            connectTimeout = HTTP_TIMEOUT_MS
            readTimeout = HTTP_TIMEOUT_MS
            setRequestProperty("Content-Type", "application/json")
        }
        try {
            conn.outputStream.use { it.write(jsonBody.toByteArray(Charsets.UTF_8)) }
            val stream = if (conn.responseCode in 200..299) conn.inputStream else conn.errorStream
            if (stream == null) return null
            BufferedReader(InputStreamReader(stream)).use { it.readText() }
        } finally {
            conn.disconnect()
        }
    }.getOrNull()

    private fun hasPermission(permission: String): Boolean =
        context.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED

    @Suppress("DEPRECATION")
    private fun ssidOf(ap: WifiScanResult): String =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            ap.wifiSsid?.toString()?.trim('"') ?: ap.SSID.orEmpty()
        } else {
            ap.SSID.orEmpty()
        }

    private fun freqToChannel(freqMhz: Int): Int = when {
        freqMhz == 2484 -> 14
        freqMhz in 2412..2472 -> (freqMhz - 2407) / 5
        freqMhz in 5170..5825 -> (freqMhz - 5000) / 5
        freqMhz in 5955..7115 -> (freqMhz - 5950) / 5
        else -> 0
    }

    private fun isOpenSecurity(caps: String?): Boolean {
        val c = caps.orEmpty().uppercase()
        return !c.contains("WPA") && !c.contains("WEP") && !c.contains("SAE") && !c.contains("OWE")
    }

    private fun securityLabel(caps: String?): String {
        val c = caps.orEmpty().uppercase()
        return when {
            c.contains("SAE") || c.contains("WPA3") -> "WPA3"
            c.contains("WPA2") -> "WPA2"
            c.contains("WPA") -> "WPA"
            c.contains("WEP") -> "WEP(weak)"
            else -> "OPEN"
        }
    }

    companion object {
        private const val HTTP_TIMEOUT_MS = 2500
    }
}
