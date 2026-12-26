package com.modelmistress.core.misty

import com.modelmistress.core.chat.ChatBackend
import com.modelmistress.core.chat.ChatMessage
import com.modelmistress.core.chat.FinishReason
import com.modelmistress.core.chat.GenerationOptions
import com.modelmistress.core.chat.GenerationStats
import com.modelmistress.core.chat.ModelCatalog
import com.modelmistress.core.chat.ModelInfo
import com.modelmistress.core.chat.ModelRouter
import com.modelmistress.core.chat.TokenSink
import com.modelmistress.core.tools.ToolCall
import com.modelmistress.core.tools.ToolClass
import com.modelmistress.core.tools.ToolOutcome
import com.modelmistress.core.tools.ToolSource
import com.modelmistress.core.tools.ToolSpec
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class WearableAiRfToolsTest {

    private val emptyBase = object : ToolSource {
        override val specs: List<ToolSpec> = emptyList()
        override fun spec(name: String): ToolSpec? = null
        override fun run(call: ToolCall): ToolOutcome = ToolOutcome.Failed("unknown tool: " + call.name)
    }

    @Test
    fun defaultModelPrefersOptimalOmniV7TierUnlessConfigured() {
        val ids = listOf(
            "LFM2.5-1.2B-Instruct-Q4_K_M",
            "omni-v7-tier-1gb-omni-v7-prune16L-Q4_K_M",
            "omni-v7-tier-2gb-omni-v7-prune24L-Q4_K_M",
        )
        assertEquals(
            "omni-v7-tier-2gb-omni-v7-prune24L-Q4_K_M",
            MistyDefaultModel.pickDefault(ids, configuredId = null),
        )
        assertEquals(
            "LFM2.5-1.2B-Instruct-Q4_K_M",
            MistyDefaultModel.pickDefault(ids, configuredId = "LFM2.5-1.2B-Instruct-Q4_K_M"),
        )
        assertEquals(
            "omni-v7-tier-1gb-omni-v7-prune16L-Q4_K_M",
            MistyDefaultModel.pickDefault(
                listOf("Bonsai-8B-Q1_0", "omni-v7-tier-1gb-omni-v7-prune16L-Q4_K_M"),
                configuredId = "missing-model",
            ),
        )
        assertNull(MistyDefaultModel.pickDefault(emptyList(), null))
    }

    @Test
    fun modelRouterResolvesAutoAndMistyToOmniV7Default() {
        val dummyBackend = object : ChatBackend {
            override fun complete(messages: List<ChatMessage>, options: GenerationOptions, sink: TokenSink): GenerationStats =
                GenerationStats(0, 0, FinishReason.STOP)
        }
        val catalog = object : ModelCatalog {
            override fun models(): List<ModelInfo> = listOf(
                ModelInfo("Bonsai-8B-Q1_0", 2048, 1_158_654_496L, "Bonsai"),
                ModelInfo("omni-v7-tier-2gb-omni-v7-prune24L-Q4_K_M", 2048, 1_967_914_880L, "omni-v7"),
            )
            override fun defaultModelId(): String? = null
            override fun backend(modelId: String): ChatBackend? = dummyBackend
        }
        val router = ModelRouter(catalog)
        assertEquals("omni-v7-tier-2gb-omni-v7-prune24L-Q4_K_M", router.resolve("auto").modelId)
        assertEquals("omni-v7-tier-2gb-omni-v7-prune24L-Q4_K_M", router.resolve("misty").modelId)
        assertEquals("omni-v7-tier-2gb-omni-v7-prune24L-Q4_K_M", router.resolve(null).modelId)
    }

    @Test
    fun featuresAndRouterOfferRfClusterToolsForWifiBleAndDevices() {
        val available = setOf(
            "rf_scan_wifi_ble",
            "rf_get_summary",
            "cluster_nodes_status",
            "wearable_device_query",
            "wearable_pet_speak",
        )
        val wifiRoute = MistyRouter.route("Scan nearby Wi-Fi networks and Bluetooth devices", available, emptyList(), false)
        assertTrue("rf_scan_wifi_ble" in wifiRoute.tools)
        assertTrue("rf_get_summary" in wifiRoute.tools)

        val wioRoute = MistyRouter.route("What paired cluster nodes and Wio Terminal sensors are online?", available, emptyList(), false)
        assertTrue("cluster_nodes_status" in wioRoute.tools)
        assertTrue("wearable_device_query" in wioRoute.tools)

        val greetingRoute = MistyRouter.route("Hello Misty!", available, emptyList(), false)
        assertTrue(greetingRoute.tools.isEmpty())
    }

    @Test
    fun toolboxExecutesPassiveRfAndClusterToolsSafely() {
        val box = WearableAiRfToolbox(
            base = emptyBase,
            rfScan = { mode -> "Passive scan(" + mode + "): 4 Wi-Fi APs, 3 BLE devices" },
            rfSummary = { q -> "AetherScan summary(filter=" + (q ?: "all") + "): ch 6 busy, 1 open AP alert" },
            clusterStatus = { "Hub 192.168.0.157:7897: wio-com21 (online), arp-2040 (online), phone-redmi (online)" },
            deviceQuery = { id, op -> "Node " + id + " op=" + op + " -> temp=24.1C light=68% sd_free=7602MB" },
            petSpeak = { id, text -> "Sent speak to " + id + ": " + text },
        )

        assertTrue(box.specs.all { it.toolClass == ToolClass.READ })
        assertNotNull(box.spec("rf_scan_wifi_ble"))
        assertNotNull(box.spec("cluster_nodes_status"))

        assertEquals(
            ToolOutcome.Ok("Passive scan(wifi): 4 Wi-Fi APs, 3 BLE devices"),
            box.run(ToolCall("rf_scan_wifi_ble", mapOf("mode" to "wifi"))),
        )
        assertEquals(
            ToolOutcome.Ok("AetherScan summary(filter=alerts): ch 6 busy, 1 open AP alert"),
            box.run(ToolCall("rf_get_summary", mapOf("query" to "alerts"))),
        )
        assertEquals(
            ToolOutcome.Ok("Hub 192.168.0.157:7897: wio-com21 (online), arp-2040 (online), phone-redmi (online)"),
            box.run(ToolCall("cluster_nodes_status", emptyMap())),
        )
        assertEquals(
            ToolOutcome.Ok("Node wio op=pet_sensors -> temp=24.1C light=68% sd_free=7602MB"),
            box.run(ToolCall("wearable_device_query", mapOf("target_device_id" to "wio", "op" to "pet_sensors"))),
        )

        val blockedOp = box.run(ToolCall("wearable_device_query", mapOf("target_device_id" to "wio", "op" to "deauth")))
        assertTrue(blockedOp is ToolOutcome.Failed)

        assertEquals(
            ToolOutcome.Ok("Sent speak to wio: Meow!"),
            box.run(ToolCall("wearable_pet_speak", mapOf("target_device_id" to "wio", "text" to "Meow!"))),
        )
    }

    @Test
    fun liveContextAttachesOnlyWhenQuestionTouchesRfOrCluster() {
        assertFalse(WearableAiRfContext.shouldAttachLiveContext("Tell me a bedtime story"))
        assertTrue(WearableAiRfContext.shouldAttachLiveContext("Which Wi-Fi channel is least congested?"))
        assertTrue(WearableAiRfContext.shouldAttachLiveContext("Is my Wio Terminal paired to the cluster?"))

        val ctx = WearableAiRfContext.buildLiveContext(
            question = "Show Wi-Fi alerts and paired Wio nodes",
            rfSummary = { "2 APs, 0 alerts" },
            clusterStatus = { "wio-com21 online" },
        )
        assertNotNull(ctx)
        assertTrue(ctx!!.contains("2 APs, 0 alerts"))
        assertTrue(ctx.contains("wio-com21 online"))
    }
}
