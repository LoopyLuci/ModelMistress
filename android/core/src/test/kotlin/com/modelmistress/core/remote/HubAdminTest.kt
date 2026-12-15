package com.modelmistress.core.remote

import com.modelmistress.core.chat.ApiException
import com.modelmistress.core.json.Json
import com.sun.net.httpserver.HttpServer
import java.net.InetSocketAddress
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

/** The management calls against a stand-in hub on loopback that answers as `POST /v1/call/{op}` does. */
class HubAdminTest {
    private class Sent(val path: String, val auth: String?, val body: Map<*, *>)

    private val sent = mutableListOf<Sent>()
    private val answers = HashMap<String, Pair<Int, String>>()

    private val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0).apply {
        createContext("/") { exchange ->
            val body = Json.parse(exchange.requestBody.readBytes().toString(Charsets.UTF_8)) as Map<*, *>
            sent.add(Sent(exchange.requestURI.path, exchange.requestHeaders.getFirst("Authorization"), body))
            val (status, text) = answers[exchange.requestURI.path.removePrefix("/v1/call/")]
                ?: (200 to """{"result":{}}""")
            val bytes = text.toByteArray()
            exchange.sendResponseHeaders(status, bytes.size.toLong())
            exchange.responseBody.use { it.write(bytes) }
        }
        start()
    }

    private val admin =
        HubAdmin(DesktopClient(DesktopHub.of("office", "http://127.0.0.1:${server.address.port}", "peer-key")))

    @After
    fun stop() = server.stop(0)

    @Test
    fun listsModelsAndProviders() {
        answers["model.list"] = 200 to """{"result":[
            {"id":"tiny","source":"folder","size_gb":1.5,"loaded":true,"deletable":true,"shown":true},
            {"id":"cloud/openai/big","source":"cloud","loaded":null,"shown":false}]}"""
        answers["provider.list"] = 200 to """{"result":{"providers":[{"id":"openai","name":"OpenAI","has_key":true,
            "shown":true,"models":[{"id":"cloud/openai/big","name":"big","shown":false}]}],
            "presets":[{"id":"groq","name":"Groq"}]}}"""

        val models = admin.models()
        assertEquals(listOf("tiny", "cloud/openai/big"), models.map { it.id })
        assertTrue(models[0].loaded && models[0].deletable && !models[0].cloud)
        assertTrue(models[1].cloud && !models[1].deletable && !models[1].shown)
        assertEquals(true, sent[0].body["include_cloud"])
        assertEquals("Bearer peer-key", sent[0].auth)

        val providers = admin.providers()
        assertTrue(providers.providers.single().hasKey)
        assertEquals("groq" to "Groq", providers.presets.single())
    }

    @Test
    fun sendsTheOperationsTheHubExpects() {
        admin.load("tiny")
        admin.setKey("openai", "sk-test")
        admin.showModel("cloud/openai/big", false)
        admin.saveProvider("mine", baseUrl = "https://example.com/v1")
        admin.setDefaultModel(null)
        assertEquals(
            listOf("model.load", "provider.key.set", "provider.show", "provider.save", "config.set"),
            sent.map { it.path.removePrefix("/v1/call/") },
        )
        assertEquals("sk-test", sent[1].body["key"])
        assertEquals(listOf("cloud/openai/big"), sent[2].body["models"])
        assertFalse(sent[3].body.containsKey("models"))
        assertEquals(mapOf("default_model" to null), sent[4].body["settings"])
    }

    @Test
    fun showsTheHubsOwnRefusal() {
        answers["model.list"] = 403 to """{"error":{"code":"forbidden","message":"this key may not manage the hub"}}"""
        val error = assertThrows(ApiException::class.java) { admin.models() }
        assertEquals("this key may not manage the hub", error.message)
    }

    @Test
    fun sendsNothingOverPlainNetworkHttp() {
        fun private(url: String) = DesktopHub.of("h", url, "k").privateRoute
        for (ok in listOf(
            "http://127.0.0.1:8000", "http://localhost:8000", "http://[::1]:8000", "http://100.101.98.77:8000",
            "http://[fd7a:115c:a1e0::1]:8000", "http://desk.tail1234.ts.net:8000", "https://example.com",
        )) {
            assertTrue(ok, private(ok))
        }
        for (no in listOf(
            "http://192.168.1.20:8000", "http://100.63.0.1:8000", "http://100.128.0.1:8000", "http://desk:8000",
            "http://100.64.0.1.example.com:8000", "http://ts.net.example.com:8000",
        )) {
            assertFalse(no, private(no))
        }
        assertTrue(DesktopHub.overlay("h", "a".repeat(64), "k").privateRoute)

        val lan = HubAdmin(DesktopClient(DesktopHub.of("lan", "http://192.0.2.1:9", "k")))
        val error = assertThrows(ApiException::class.java) { lan.setKey("openai", "sk-test") }
        assertEquals("private_link_needed", error.code)
    }
}
