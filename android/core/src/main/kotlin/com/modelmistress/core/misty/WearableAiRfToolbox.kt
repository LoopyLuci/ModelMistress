package com.modelmistress.core.misty

import com.modelmistress.core.tools.Bounded
import com.modelmistress.core.tools.ToolCall
import com.modelmistress.core.tools.ToolClass
import com.modelmistress.core.tools.ToolOutcome
import com.modelmistress.core.tools.ToolParameter
import com.modelmistress.core.tools.ToolSource
import com.modelmistress.core.tools.ToolSpec

/**
 * Passive, defensive Wi-Fi/BLE (AetherScan) and WearableAI Cluster Mesh tools exposed to Misty.
 *
 * Strictly read-only / passive visibility and diagnostics: AP/SSID/BSSID/channel/RSSI/security inventory,
 * BLE advertisement & bonded device discovery, channel congestion, defensive security posture alerts,
 * paired-node topology, and benign pet speech display on the owner's paired devices.
 */
class WearableAiRfToolbox(
    private val base: ToolSource,
    private val rfScan: (mode: String) -> String,
    private val rfSummary: (query: String?) -> String,
    private val clusterStatus: () -> String,
    private val deviceQuery: (targetDeviceId: String, op: String) -> String,
    private val petSpeak: (targetDeviceId: String, text: String) -> String,
) : ToolSource {

    override val specs: List<ToolSpec> = base.specs + listOf(
        ToolSpec(
            name = "rf_scan_wifi_ble",
            toolClass = ToolClass.READ,
            description = "Run a passive, defensive Wi-Fi and Bluetooth/BLE scan using this phone's radios and the WearableAI AetherScan Bridge. Returns nearby APs (SSID, BSSID, channel, RSSI, security), BLE advertisements, and paired Bluetooth devices.",
            parameters = listOf(
                ToolParameter(
                    name = "mode",
                    description = "Scan mode: 'all' (default), 'wifi', or 'ble'.",
                    required = false,
                ),
            ),
        ),
        ToolSpec(
            name = "rf_get_summary",
            toolClass = ToolClass.READ,
            description = "Read passive Wi-Fi/BLE AetherScan topology, 2.4/5/6 GHz channel congestion, and defensive security posture alerts (open networks, weak encryption, evil-twin, unknown BLE trackers). Optional query filters by SSID, BSSID, vendor, channel, or 'alerts'.",
            parameters = listOf(
                ToolParameter(
                    name = "query",
                    description = "Optional filter keyword (e.g. SSID, BSSID, vendor, channel number, 'alerts', 'channels', 'ble', or 'wifi').",
                    required = false,
                ),
            ),
        ),
        ToolSpec(
            name = "cluster_nodes_status",
            toolClass = ToolClass.READ,
            description = "List all WearableAI Cluster Mesh paired devices and nodes (Wio Terminal, ARP-2040, Desktop Hub, Redmi Phone), their online status, active transport routes (USB-Serial, Wi-Fi, BLE), RSSI, and recent routes.",
            parameters = emptyList(),
        ),
        ToolSpec(
            name = "wearable_device_query",
            toolClass = ToolClass.READ,
            description = "Query read-only telemetry or status from a paired WearableAI device (such as Wio Terminal or ARP-2040) through the Cluster Mesh Router.",
            parameters = listOf(
                ToolParameter(
                    name = "target_device_id",
                    description = "Target device ID or alias, e.g. 'wio', 'arp-2040', or a node ID from cluster_nodes_status.",
                    required = true,
                ),
                ToolParameter(
                    name = "op",
                    description = "Read-only operation, e.g. 'pet_sensors' (default), 'status', or 'aether_scan_status'.",
                    required = false,
                ),
            ),
        ),
        ToolSpec(
            name = "wearable_pet_speak",
            toolClass = ToolClass.READ,
            description = "Send a short speech bubble reply to a paired WearableAI pet device (Wio Terminal or ARP-2040) via the Cluster Mesh Router.",
            parameters = listOf(
                ToolParameter(
                    name = "target_device_id",
                    description = "Target device ID or alias, e.g. 'wio' or 'arp-2040'.",
                    required = true,
                ),
                ToolParameter(
                    name = "text",
                    description = "Short message to show on the pet screen.",
                    required = true,
                ),
            ),
        ),
    )

    override fun spec(name: String): ToolSpec? = specs.firstOrNull { it.name == name }

    override fun run(call: ToolCall): ToolOutcome = when (call.name) {
        "rf_scan_wifi_ble" -> runSafe {
            val mode = call.arguments["mode"]?.trim()?.lowercase()?.takeIf { it in VALID_MODES } ?: "all"
            rfScan(mode)
        }
        "rf_get_summary" -> runSafe {
            val query = call.arguments["query"]?.trim()?.takeIf { it.isNotEmpty() }
            rfSummary(query)
        }
        "cluster_nodes_status" -> runSafe { clusterStatus() }
        "wearable_device_query" -> runSafe {
            val target = call.arguments["target_device_id"]?.trim().orEmpty()
            if (target.isEmpty()) throw IllegalArgumentException("target_device_id is required")
            val op = call.arguments["op"]?.trim()?.takeIf { it.isNotEmpty() } ?: "pet_sensors"
            if (op.lowercase() !in ALLOWED_READ_OPS) {
                throw IllegalArgumentException("Unsupported read-only op '$op'. Allowed: " + ALLOWED_READ_OPS.joinToString())
            }
            deviceQuery(target, op)
        }
        "wearable_pet_speak" -> runSafe {
            val target = call.arguments["target_device_id"]?.trim().orEmpty()
            val text = call.arguments["text"]?.trim().orEmpty()
            if (target.isEmpty()) throw IllegalArgumentException("target_device_id is required")
            if (text.isEmpty()) throw IllegalArgumentException("text is required")
            petSpeak(target, text.take(160))
        }
        else -> base.run(call)
    }

    private fun runSafe(block: () -> String): ToolOutcome = try {
        ToolOutcome.Ok(Bounded.cap(block()))
    } catch (error: Exception) {
        ToolOutcome.Failed(error.message ?: "RF/Cluster tool failed")
    }

    companion object {
        private val VALID_MODES = setOf("all", "wifi", "ble")
        private val ALLOWED_READ_OPS = setOf("pet_sensors", "status", "ping", "aether_scan_status", "aether_scan_now")
    }
}

/**
 * Grounded live-context helper: when the owner asks about Wi-Fi, Bluetooth, BLE, AetherScan, paired devices,
 * Wio Terminal, ARP-2040, or Cluster Mesh nodes, attaches a concise live telemetry snapshot so Misty answers
 * accurately with real observed data.
 */
object WearableAiRfContext {
    private val RF_WORDS = Regex(
        """\b(wi-?fi|bluetooth|ble|ssid|bssid|rssi|aetherscan|channels?|congestion|beacons?|sniff(ing|er)?|scan(ning|ner)?|rf|wireless|trackers?|airtags?|evil[- ]?twin|open networks?|encryption)\b""",
        RegexOption.IGNORE_CASE,
    )
    private val CLUSTER_WORDS = Regex(
        """\b(wio|arp-?2040|wearables?|cluster|mesh|paired|nodes?|nori|pet|sensors?|hub|routes?|devices?)\b""",
        RegexOption.IGNORE_CASE,
    )

    private const val MAX_CONTEXT_CHARS = 2600

    fun mentionsRf(question: String): Boolean = RF_WORDS.containsMatchIn(question)

    fun mentionsCluster(question: String): Boolean = CLUSTER_WORDS.containsMatchIn(question)

    fun shouldAttachLiveContext(question: String): Boolean =
        mentionsRf(question) || mentionsCluster(question)

    fun buildLiveContext(
        question: String,
        rfSummary: (String?) -> String,
        clusterStatus: () -> String,
    ): String? {
        val wantRf = mentionsRf(question)
        val wantCluster = mentionsCluster(question)
        if (!wantRf && !wantCluster) return null
        val parts = mutableListOf<String>()
        if (wantRf) {
            runCatching { rfSummary(null) }.getOrNull()?.takeIf { it.isNotBlank() }?.let {
                parts += "[Live Passive Wi-Fi/BLE & AetherScan Telemetry]\n" + it
            }
        }
        if (wantCluster) {
            runCatching { clusterStatus() }.getOrNull()?.takeIf { it.isNotBlank() }?.let {
                parts += "[Live WearableAI Cluster & Paired Devices]\n" + it
            }
        }
        if (parts.isEmpty()) return null
        val combined = parts.joinToString("\n\n")
        return if (combined.length <= MAX_CONTEXT_CHARS) {
            combined
        } else {
            combined.take(MAX_CONTEXT_CHARS - 24) + "\n...(truncated)"
        }
    }
}
