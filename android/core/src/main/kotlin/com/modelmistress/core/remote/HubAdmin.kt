package com.modelmistress.core.remote

/** A model the hub lists: a file on that machine, or a cloud provider's (`cloud/<provider>/<model>`). */
data class HubModel(
    val id: String,
    val cloud: Boolean,
    val sizeGb: Double?,
    val loaded: Boolean,
    /** The hub downloaded it, so it may delete it. */
    val deletable: Boolean,
    /** Offered in the model pickers. */
    val shown: Boolean,
)

data class HubProviderModel(val id: String, val name: String, val shown: Boolean)

/** A cloud provider. Its API key stays on the hub; only whether there is one is known here. */
data class HubProvider(
    val id: String,
    val name: String,
    val hasKey: Boolean,
    val shown: Boolean,
    val models: List<HubProviderModel>,
)

data class HubProviders(val providers: List<HubProvider>, val presets: List<Pair<String, String>>)

data class HubJob(val id: String, val model: String, val status: String, val percent: Double, val message: String)

data class HubSearchHit(val repo: String, val downloads: Long)

data class HubFile(val file: String, val sizeGb: Double, val pull: String)

data class HubUse(val name: String, val requests: Long, val errors: Long, val tokens: Long)

/**
 * The hub's models and cloud providers, managed from this device. Every method is one request and blocks, so call it off
 * the main thread. It throws [com.modelmistress.core.chat.ApiException] with the hub's own message.
 */
class HubAdmin(private val client: DesktopClient) {

    fun status(): String {
        val s = map(client.call("service.status"))
        val system = map(s["system"])
        val total = number(system["total_mb"])
        val free = number(system["available_mb"])
        val memory = if (total != null && free != null) {
            ", %.1f of %.1f GB memory free".format(free / 1024, total / 1024)
        } else {
            ""
        }
        return "Hub ${s["version"] ?: "?"}$memory, ${list(s["loaded"]).size} model(s) loaded"
    }

    fun models(): List<HubModel> =
        list(client.call("model.list", mapOf("include_cloud" to true))).map { entry ->
            val m = map(entry)
            HubModel(
                id = text(m["id"]),
                cloud = m["source"] == "cloud",
                sizeGb = number(m["size_gb"]),
                loaded = m["loaded"] == true,
                deletable = m["source"] != "cloud" && m["deletable"] != false,
                shown = m["shown"] != false,
            )
        }

    fun load(model: String) {
        client.call("model.load", mapOf("model" to model))
    }

    fun unload(model: String) {
        client.call("model.unload", mapOf("model" to model))
    }

    fun delete(model: String) {
        client.call("model.delete", mapOf("model" to model))
    }

    fun search(query: String): List<HubSearchHit> =
        list(client.call("model.search", mapOf("query" to query))).map { entry ->
            val m = map(entry)
            HubSearchHit(text(m["repo"]), number(m["downloads"])?.toLong() ?: 0L)
        }

    /** A repository's model files; vision projectors come with their model and are left out. */
    fun files(repo: String): List<HubFile> =
        list(client.call("model.files", mapOf("model" to repo))).mapNotNull { entry ->
            val m = map(entry)
            val pull = m["pull"] as? String ?: return@mapNotNull null
            HubFile(text(m["file"]), number(m["size_gb"]) ?: 0.0, pull)
        }

    fun pull(model: String, file: String? = null) {
        client.call("model.pull", buildMap<String, Any?> {
            put("model", model)
            if (file != null) put("file", file)
        })
    }

    fun jobs(): List<HubJob> =
        list(client.call("job.list")).map { entry ->
            val m = map(entry)
            HubJob(
                id = text(m["job"]),
                model = text(m["model"]),
                status = text(m["status"]),
                percent = number(m["percent"]) ?: 0.0,
                message = text(m["message"]),
            )
        }

    fun cancelJob(id: String) {
        client.call("job.cancel", mapOf("job" to id))
    }

    fun restartJob(id: String) {
        client.call("job.restart", mapOf("job" to id))
    }

    fun providers(): HubProviders {
        val root = map(client.call("provider.list"))
        return HubProviders(
            providers = list(root["providers"]).map { entry ->
                val p = map(entry)
                HubProvider(
                    id = text(p["id"]),
                    name = text(p["name"]),
                    hasKey = p["has_key"] == true,
                    shown = p["shown"] != false,
                    models = list(p["models"]).map { model ->
                        val m = map(model)
                        HubProviderModel(text(m["id"]), text(m["name"]), m["shown"] != false)
                    },
                )
            },
            presets = list(root["presets"]).map { text(map(it)["id"]) to text(map(it)["name"]) },
        )
    }

    /** Adds a provider (a preset id alone is enough) or a model name to one. */
    fun saveProvider(id: String, baseUrl: String? = null, model: String? = null) {
        client.call("provider.save", buildMap<String, Any?> {
            put("id", id)
            if (baseUrl != null) put("base_url", baseUrl)
            if (model != null) put("models", listOf(model))
        })
    }

    fun removeProvider(id: String) {
        client.call("provider.remove", mapOf("id" to id))
    }

    /** Sends an API key to the hub, which keeps it; an empty one removes it. It is not kept on this device. */
    fun setKey(id: String, key: String) {
        client.call("provider.key.set", mapOf("id" to id, "key" to key))
    }

    fun refreshProvider(id: String) {
        client.call("provider.refresh", mapOf("id" to id))
    }

    fun showProvider(id: String, show: Boolean) {
        client.call("provider.show", mapOf("provider" to id, "show" to show))
    }

    fun showModel(id: String, show: Boolean) {
        client.call("provider.show", mapOf("models" to listOf(id), "show" to show))
    }

    /** The model that answers a request naming none: a model, a cloud model or `auto` (the router). */
    fun defaultModel(): String? = map(client.call("config.get"))["default_model"] as? String

    fun setDefaultModel(model: String?) {
        client.call("config.set", mapOf("settings" to mapOf("default_model" to model)))
    }

    /** What each model has been asked since the hub started, then what each peer key has used. */
    fun usage(): Pair<List<HubUse>, List<HubUse>> {
        val models = map(client.call("metrics.get")).map { (id, value) -> use(id.toString(), map(value)) }
        val keys = list(client.call("usage.get")).map { map(it) }.map { use(text(it["peer"]), it) }
        return models.sortedByDescending { it.requests } to keys.filter { it.requests > 0 }
    }

    private fun use(name: String, m: Map<*, *>) = HubUse(
        name = name,
        requests = number(m["requests"])?.toLong() ?: 0L,
        errors = number(m["errors"])?.toLong() ?: 0L,
        tokens = (number(m["prompt_tokens"])?.toLong() ?: 0L) + (number(m["completion_tokens"])?.toLong() ?: 0L),
    )

    private fun map(value: Any?): Map<*, *> = value as? Map<*, *> ?: emptyMap<Any, Any>()

    private fun list(value: Any?): List<*> = value as? List<*> ?: emptyList<Any>()

    private fun text(value: Any?): String = value as? String ?: ""

    private fun number(value: Any?): Double? = (value as? Number)?.toDouble()
}
