package com.modelmistress.core.remote

import com.modelmistress.core.json.Json
import com.sun.net.httpserver.HttpServer
import java.net.InetSocketAddress
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** The orchestrator calls against a stand-in hub on loopback that answers as `POST /v1/call/{op}` does. */
class AgentsAdminTest {
    private class Sent(val op: String, val body: Map<*, *>)

    private val sent = mutableListOf<Sent>()
    private val answers = HashMap<String, String>()

    private val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0).apply {
        createContext("/") { exchange ->
            val body = Json.parse(exchange.requestBody.readBytes().toString(Charsets.UTF_8)) as Map<*, *>
            val op = exchange.requestURI.path.removePrefix("/v1/call/")
            sent.add(Sent(op, body))
            val bytes = (answers[op] ?: """{"result":{}}""").toByteArray()
            exchange.sendResponseHeaders(200, bytes.size.toLong())
            exchange.responseBody.use { it.write(bytes) }
        }
        start()
    }

    private val admin =
        AgentsAdmin(DesktopClient(DesktopHub.of("office", "http://127.0.0.1:${server.address.port}", "peer-key")))

    @After
    fun stop() = server.stop(0)

    @Test
    fun readsStatusAndSettingsByPath() {
        answers["agents.status"] = """{"result":{"enabled":false,"running":false,"paused":true,"publishing":false,
            "sandbox":"auto","lanes_enabled":2,"tasks":{"queued":3,"needs_owner":1}}}"""
        answers["agents.settings.get"] = """{"result":{"enabled":false,"default_mode":"work","lease_secs":60,
            "watchdog_secs":null,"publish":{"enabled":false,"open_pr":true},"run":{"memory_mib":2048}}}"""

        val status = admin.status()
        assertFalse(status.enabled)
        assertTrue(status.paused)
        assertEquals(mapOf("queued" to 3, "needs_owner" to 1), status.tasks)
        val settings = admin.settings()
        assertFalse(settings.flag("publish.enabled"))
        assertTrue(settings.flag("publish.open_pr"))
        assertEquals(60L, settings.number("lease_secs"))
        assertEquals(2048L, settings.number("run.memory_mib"))
        assertNull(settings.number("watchdog_secs"))
        assertEquals("work", settings.text("default_mode"))
        assertFalse("a missing value reads as off", settings.flag("run.verify"))
    }

    @Test
    fun everySwitchAndNumberIsASettingTheHubKnows() {
        val known = setOf(
            "enabled", "paused", "default_mode", "watchdog_secs", "lease_secs", "backoff_secs", "backoff_max_secs",
            "quota_wait_secs", "poll_ms", "token_max_requests", "token_max_tokens",
        )
        val nested = setOf("publish", "run")
        (AgentSettings.SWITCHES + AgentSettings.NUMBERS).forEach {
            val top = it.path.substringBefore('.')
            assertTrue(it.path, if ('.' in it.path) top in nested else it.path in known)
        }
        assertEquals(AgentSettings.SWITCHES.size, AgentSettings.SWITCHES.map { it.path }.toSet().size)
    }

    @Test
    fun aSettingGoesAsANestedPatch() {
        assertEquals(mapOf("enabled" to true), AgentSettings.patch("enabled", true))
        assertEquals(mapOf("publish" to mapOf("enabled" to true)), AgentSettings.patch("publish.enabled", true))
        admin.set("run.memory_mib", 1024L)
        admin.set("watchdog_secs", null)
        assertEquals("agents.settings.set", sent[0].op)
        assertEquals(mapOf("run" to mapOf("memory_mib" to 1024L)), sent[0].body)
        assertTrue(sent[1].body.containsKey("watchdog_secs"))
        assertNull(sent[1].body["watchdog_secs"])
    }

    @Test
    fun sandboxChoiceAndProbe() {
        answers["agents.sandbox.get"] = """{"result":{"sandbox":{"backend":"auto","wsl_base":null},
            "backends":["wsl","linux","appcontainer"],"offered_here":["appcontainer"]}}"""
        answers["agents.sandbox.probe"] = """{"result":{"usable":false,"backends":[{"backend":"appcontainer",
            "passed":false,"detail":"no network blocking"}],"note":""}}"""

        val info = admin.sandbox()
        assertEquals("auto", info.backend)
        assertEquals(listOf("wsl", "linux", "appcontainer"), info.backends)
        assertEquals(listOf("appcontainer"), info.offeredHere)
        val probe = admin.probeSandbox()
        assertFalse(probe.usable)
        assertEquals("no network blocking", probe.reports.single().detail)
        admin.setSandbox("wsl")
        assertEquals("agents.sandbox.set", sent.last().op)
        assertEquals(mapOf("backend" to "wsl"), sent.last().body)
    }

    @Test
    fun projectPrivacyKeepsDefaultsAsNull() {
        answers["project.list"] = """{"result":{"projects":[{"id":"repo","data_class":"working","profile":null,
            "internet":"none","allow_paid":null,"effective":{"profile":"local_only","internet":"none","allow_paid":false}}]}}"""
        val p = admin.projects().single()
        assertNull(p.profile)
        assertEquals("none", p.internet)
        assertNull(p.allowPaid)
        assertEquals("local_only", p.effectiveProfile)
        assertFalse(p.effectiveAllowPaid)

        admin.setProject("repo", "profile", null)
        admin.setProject("repo", "allow_paid", true)
        assertEquals("project.set", sent[1].op)
        assertTrue(sent[1].body.containsKey("profile") && sent[1].body["profile"] == null)
        assertEquals(true, sent[2].body["allow_paid"])
        // never a path or a program: those stay on the desktop
        assertTrue(sent.none { it.body.containsKey("repo") || it.body.containsKey("binary") })
    }

    @Test
    fun spendLimitsPricesAndUsage() {
        answers["provider.policy.limits.get"] = """{"result":{"record_usage":true,"limits_enabled":false,
            "refuse_unpriced":true,"per_day":5.5,"projects":{"repo":1},"providers":{"openai":2.5}}}"""
        answers["provider.policy.prices.get"] = """{"result":{"prices":{"openai/big":{"input_per_mtok":1,
            "output_per_mtok":4,"reasoning_per_mtok":null}}}}"""
        answers["provider.policy.usage"] = """{"result":{"totals":{"calls":3,"input_tokens":10,"output_tokens":5,
            "reasoning_tokens":1,"cost_usd":0.25,"unknown_cost_calls":1},"groups":{"openai":{"calls":3,
            "input_tokens":10,"output_tokens":5,"reasoning_tokens":1,"cost_usd":0.25,"unknown_cost_calls":1}}}}"""

        val limits = admin.limits()
        assertEquals(5.5, limits.perDay!!, 0.0)
        assertEquals(mapOf("repo" to 1.0), limits.projects)
        assertEquals(mapOf("openai" to 2.5), limits.providers)
        assertTrue(limits.refuseUnpriced)
        assertFalse(limits.limitsEnabled)
        val price = admin.prices().single()
        assertEquals("openai/big", price.key)
        assertEquals(4.0, price.output, 0.0)
        assertNull(price.reasoning)
        val (all, groups) = admin.usage()
        assertEquals(16L, all.tokens)
        assertEquals(1L, all.unknownCostCalls)
        assertEquals(3L, groups.getValue("openai").calls)

        admin.setCap(AgentsAdmin.CapScope.ALL, null, null)
        admin.setCap(AgentsAdmin.CapScope.PROVIDER, "openai", 3.0)
        admin.setPrice("openai/big", 1.0, 4.0)
        admin.removePrice("openai/big")
        assertTrue(sent[sent.size - 4].body.containsKey("per_day"))
        assertEquals(mapOf("providers" to mapOf("openai" to 3.0)), sent[sent.size - 3].body)
        assertEquals(mapOf("input_per_mtok" to 1.0, "output_per_mtok" to 4.0), sent[sent.size - 2].body["price"])
        assertNull(sent.last().body["price"])
        assertTrue(sent.last().body.containsKey("price"))
    }

    @Test
    fun tasksOfferOnlyTheActionsTheirStateAllows() {
        answers["task.list"] = """{"result":{"tasks":[
            {"id":"a","project":"repo","state":"needs_owner","attempts":1,"max_attempts":3,"lane":"x","reason":"flagged","brief":"b"},
            {"id":"b","project":"repo","state":"running","attempts":1,"max_attempts":3,"lane":null,"reason":null,"brief":""},
            {"id":"c","project":"repo","state":"succeeded","attempts":1,"max_attempts":3,"lane":null,"reason":null,"brief":""},
            {"id":"d","project":"repo","state":"failed","attempts":3,"max_attempts":3,"lane":null,"reason":null,"brief":""}]}}"""
        val (a, b, c, d) = admin.tasks()
        assertTrue(a.canApprove && a.canRetry && a.canCancel)
        assertTrue(b.canCancel && !b.canApprove && !b.canRetry && b.active)
        assertTrue(!c.canCancel && !c.canRetry && !c.canApprove)
        assertTrue(d.canRetry && !d.canCancel)
        assertEquals("flagged", a.reason)
        assertNull(b.lane)

        admin.approve("a")
        admin.cancel("b")
        admin.retry("d")
        admin.pauseQueue()
        admin.resumeQueue()
        assertEquals(
            listOf("task.list", "task.approve", "task.cancel", "task.retry", "task.pause", "task.resume"),
            sent.map { it.op },
        )
        assertEquals("a", sent[1].body["id"])
    }
}
