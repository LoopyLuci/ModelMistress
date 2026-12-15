package com.modelmistress.core.remote

/** The orchestrator's state as `agents.status` reports it. */
data class AgentsStatus(
    val enabled: Boolean,
    val running: Boolean,
    val paused: Boolean,
    val publishing: Boolean,
    val sandbox: String,
    val lanesEnabled: Int,
    val tasks: Map<String, Int>,
)

/** One orchestrator setting the screen shows: a switch ([number] false) or a number, at a dotted path in the settings. */
data class AgentSetting(val path: String, val label: String, val number: Boolean = false, val help: String = "")

/**
 * What `agents.settings.get` answered, read by dotted path (`publish.enabled`). A missing value reads as off or empty;
 * [patch] builds the nested body `agents.settings.set` wants (`{"publish": {"enabled": true}}`).
 */
class AgentSettings(private val root: Map<*, *>) {
    fun value(path: String): Any? {
        var at: Any? = root
        for (part in path.split('.')) at = (at as? Map<*, *>)?.get(part)
        return at
    }

    fun flag(path: String): Boolean = value(path) == true

    fun number(path: String): Long? = (value(path) as? Number)?.toLong()

    fun text(path: String): String? = value(path) as? String

    companion object {
        fun patch(path: String, value: Any?): Map<String, Any?> {
            val parts = path.split('.').asReversed()
            var inner: Map<String, Any?> = mapOf(parts.first() to value)
            for (part in parts.drop(1)) inner = mapOf(part to inner)
            return inner
        }

        /** The switches: the master switch and publishing are off by default on the hub. */
        val SWITCHES = listOf(
            AgentSetting("enabled", "Orchestrator (master switch)", help = "Off: no queue runs and no task is accepted."),
            AgentSetting("paused", "Queue paused", help = "Nothing new is taken into work; running tasks finish."),
            AgentSetting("publish.enabled", "Publishing", help = "Push the agent's branch after a task. Off by default."),
            AgentSetting("publish.open_pr", "Open a pull request after the push"),
            AgentSetting("publish.draft", "The pull request is a draft"),
            AgentSetting("publish.scope_check", "Publish only paths inside the task's scope"),
            AgentSetting("publish.secret_scan", "Scan added content for credentials"),
            AgentSetting("publish.flag_check", "Flagged paths (CI, hooks, rules) need my yes"),
            AgentSetting("run.scope_check", "Refuse changes outside the task's scope"),
            AgentSetting("run.verify", "Run the task's verify commands"),
            AgentSetting("run.bundle", "Make a git bundle of the change"),
            AgentSetting("run.audit_readonly_files", "Audit: files read-only"),
            AgentSetting("run.probe_cache", "Reuse a passing sandbox probe"),
        )

        val NUMBERS = listOf(
            AgentSetting("watchdog_secs", "Watchdog seconds (empty: off)", number = true),
            AgentSetting("lease_secs", "Lease seconds", number = true),
            AgentSetting("backoff_secs", "Retry wait seconds", number = true),
            AgentSetting("backoff_max_secs", "Longest retry wait seconds", number = true),
            AgentSetting("quota_wait_secs", "Wait after a quota error, seconds", number = true),
            AgentSetting("poll_ms", "Queue poll milliseconds", number = true),
            AgentSetting("token_max_requests", "Run token: requests", number = true),
            AgentSetting("token_max_tokens", "Run token: tokens", number = true),
            AgentSetting("run.memory_mib", "Sandbox memory MiB", number = true),
            AgentSetting("run.max_processes", "Sandbox processes", number = true),
            AgentSetting("run.cpu_percent", "Sandbox CPU percent", number = true),
            AgentSetting("run.verify_timeout_secs", "Verify timeout seconds", number = true),
            AgentSetting("run.probe_cache_secs", "Probe cache seconds", number = true),
            AgentSetting("publish.max_files", "Publish: most files", number = true),
            AgentSetting("publish.max_commits", "Publish: most commits", number = true),
        )

        val MODES = listOf("work", "audit", "safe")
    }
}

data class SandboxInfo(val backend: String, val backends: List<String>, val offeredHere: List<String>)

data class ProbeReport(val backend: String, val passed: Boolean, val detail: String)

data class SandboxProbe(val usable: Boolean, val reports: List<ProbeReport>, val note: String)

/** A project's privacy record; a null profile, internet or allowPaid follows the hub's defaults. */
data class AgentProject(
    val id: String,
    val dataClass: String,
    val profile: String?,
    val internet: String?,
    val allowPaid: Boolean?,
    val effectiveProfile: String,
    val effectiveInternet: String,
    val effectiveAllowPaid: Boolean,
)

data class PrivacyDefaults(val profile: String, val internet: String, val allowPaid: Boolean)

data class SpendLimits(
    val recordUsage: Boolean,
    val limitsEnabled: Boolean,
    val refuseUnpriced: Boolean,
    val perDay: Double?,
    val projects: Map<String, Double>,
    val providers: Map<String, Double>,
)

data class ModelPrice(val key: String, val input: Double, val output: Double, val reasoning: Double?)

data class SpendTotals(val calls: Long, val costUsd: Double, val unknownCostCalls: Long, val tokens: Long)

data class AgentTask(
    val id: String,
    val project: String,
    val state: String,
    val attempts: Int,
    val maxAttempts: Int,
    val lane: String?,
    val reason: String?,
    val brief: String,
) {
    val active get() = state in ACTIVE
    val canApprove get() = state == "needs_owner"
    val canRetry get() = state in setOf("queued", "blocked", "failed", "cancelled", "needs_owner")
    val canCancel get() = state !in DONE

    companion object {
        val DONE = setOf("succeeded", "failed", "cancelled")
        val ACTIVE = setOf("leased", "running", "verifying", "publishing")
    }
}

/**
 * The hub's orchestrator (`agents.*`, `task.*`, `project.*`, `provider.policy.*`), managed from this device. The hub
 * answers only for a key its owner let manage it, over this machine, Tailscale or the Transferd overlay. Every method
 * is one request and blocks, so call it off the main thread. It throws [com.modelmistress.core.chat.ApiException].
 */
class AgentsAdmin(private val client: DesktopClient) {

    fun status(): AgentsStatus = parseStatus(client.call("agents.status"))

    fun settings(): AgentSettings = AgentSettings(map(client.call("agents.settings.get")))

    /** Sets one setting, by dotted path; the hub refuses a bad value and changes nothing. */
    fun set(path: String, value: Any?) {
        client.call("agents.settings.set", AgentSettings.patch(path, value))
    }

    fun sandbox(): SandboxInfo = parseSandbox(client.call("agents.sandbox.get"))

    fun setSandbox(backend: String) {
        client.call("agents.sandbox.set", mapOf("backend" to backend))
    }

    fun probeSandbox(): SandboxProbe = parseProbe(client.call("agents.sandbox.probe"))

    fun defaults(): PrivacyDefaults {
        val d = map(client.call("provider.policy.defaults.get"))
        return PrivacyDefaults(text(d["profile"]), text(d["internet"]), d["allow_paid"] == true)
    }

    fun setDefaults(profile: String? = null, internet: String? = null, allowPaid: Boolean? = null) {
        client.call("provider.policy.defaults.set", buildMap<String, Any?> {
            if (profile != null) put("profile", profile)
            if (internet != null) put("internet", internet)
            if (allowPaid != null) put("allow_paid", allowPaid)
        })
    }

    fun projects(): List<AgentProject> = parseProjects(client.call("project.list"))

    /** Sets a project's privacy field; [value] null sends `null`, which goes back to the hub default. */
    fun setProject(id: String, field: String, value: Any?) {
        client.call("project.set", mapOf("id" to id, field to value))
    }

    fun limits(): SpendLimits = parseLimits(client.call("provider.policy.limits.get"))

    fun setLimit(field: String, value: Boolean) {
        client.call("provider.policy.limits.set", mapOf(field to value))
    }

    /** A cap in dollars per UTC day; [name] null is the all-together cap, and a null [dollars] removes the cap. */
    fun setCap(scope: CapScope, name: String?, dollars: Double?) {
        val body = when (scope) {
            CapScope.ALL -> mapOf("per_day" to dollars)
            CapScope.PROJECT -> mapOf("projects" to mapOf(requireNotNull(name) to dollars))
            CapScope.PROVIDER -> mapOf("providers" to mapOf(requireNotNull(name) to dollars))
        }
        client.call("provider.policy.limits.set", body)
    }

    fun prices(): List<ModelPrice> = parsePrices(client.call("provider.policy.prices.get"))

    fun setPrice(key: String, input: Double, output: Double, reasoning: Double? = null) {
        client.call("provider.policy.prices.set", mapOf("key" to key, "price" to buildMap<String, Any?> {
            put("input_per_mtok", input)
            put("output_per_mtok", output)
            if (reasoning != null) put("reasoning_per_mtok", reasoning)
        }))
    }

    fun removePrice(key: String) {
        client.call("provider.policy.prices.set", mapOf("key" to key, "price" to null))
    }

    fun usage(): Pair<SpendTotals, Map<String, SpendTotals>> {
        val r = map(client.call("provider.policy.usage", mapOf("group_by" to "provider")))
        return totals(r["totals"]) to map(r["groups"]).entries.associate { (k, v) -> k.toString() to totals(v) }
    }

    fun tasks(): List<AgentTask> = parseTasks(client.call("task.list", mapOf("limit" to 50)))

    fun approve(id: String) = task("task.approve", id)

    fun cancel(id: String) = task("task.cancel", id)

    fun retry(id: String) = task("task.retry", id)

    /** Pauses or resumes the whole queue: the hub has no per-task hold. */
    fun pauseQueue() {
        client.call("task.pause")
    }

    fun resumeQueue() {
        client.call("task.resume")
    }

    private fun task(op: String, id: String) {
        client.call(op, mapOf("id" to id))
    }

    enum class CapScope { ALL, PROJECT, PROVIDER }

    companion object {
        fun parseStatus(v: Any?): AgentsStatus {
            val m = map(v)
            return AgentsStatus(
                enabled = m["enabled"] == true,
                running = m["running"] == true,
                paused = m["paused"] == true,
                publishing = m["publishing"] == true,
                sandbox = text(m["sandbox"]),
                lanesEnabled = (m["lanes_enabled"] as? Number)?.toInt() ?: 0,
                tasks = map(m["tasks"]).entries.associate { (k, n) -> k.toString() to ((n as? Number)?.toInt() ?: 0) },
            )
        }

        fun parseSandbox(v: Any?): SandboxInfo {
            val m = map(v)
            return SandboxInfo(
                backend = text(map(m["sandbox"])["backend"]),
                backends = list(m["backends"]).map { text(it) },
                offeredHere = list(m["offered_here"]).map { text(it) },
            )
        }

        fun parseProbe(v: Any?): SandboxProbe {
            val m = map(v)
            return SandboxProbe(
                usable = m["usable"] == true,
                reports = list(m["backends"]).map {
                    val r = map(it)
                    ProbeReport(text(r["backend"]), r["passed"] == true, text(r["detail"]))
                },
                note = text(m["note"]),
            )
        }

        fun parseProjects(v: Any?): List<AgentProject> = list(map(v)["projects"]).map {
            val p = map(it)
            val e = map(p["effective"])
            AgentProject(
                id = text(p["id"]),
                dataClass = text(p["data_class"]),
                profile = p["profile"] as? String,
                internet = p["internet"] as? String,
                allowPaid = p["allow_paid"] as? Boolean,
                effectiveProfile = text(e["profile"]),
                effectiveInternet = text(e["internet"]),
                effectiveAllowPaid = e["allow_paid"] == true,
            )
        }

        fun parseLimits(v: Any?): SpendLimits {
            val m = map(v)
            fun caps(x: Any?) = map(x).entries.mapNotNull { (k, n) -> (n as? Number)?.let { k.toString() to it.toDouble() } }.toMap()
            return SpendLimits(
                recordUsage = m["record_usage"] != false,
                limitsEnabled = m["limits_enabled"] == true,
                refuseUnpriced = m["refuse_unpriced"] == true,
                perDay = (m["per_day"] as? Number)?.toDouble(),
                projects = caps(m["projects"]),
                providers = caps(m["providers"]),
            )
        }

        fun parsePrices(v: Any?): List<ModelPrice> = map(map(v)["prices"]).entries.map { (k, p) ->
            val m = map(p)
            ModelPrice(
                k.toString(),
                (m["input_per_mtok"] as? Number)?.toDouble() ?: 0.0,
                (m["output_per_mtok"] as? Number)?.toDouble() ?: 0.0,
                (m["reasoning_per_mtok"] as? Number)?.toDouble(),
            )
        }.sortedBy { it.key }

        fun parseTasks(v: Any?): List<AgentTask> = list(map(v)["tasks"]).map {
            val t = map(it)
            AgentTask(
                id = text(t["id"]),
                project = text(t["project"]),
                state = text(t["state"]),
                attempts = (t["attempts"] as? Number)?.toInt() ?: 0,
                maxAttempts = (t["max_attempts"] as? Number)?.toInt() ?: 0,
                lane = t["lane"] as? String,
                reason = t["reason"] as? String,
                brief = text(t["brief"]),
            )
        }

        private fun totals(v: Any?): SpendTotals {
            val m = map(v)
            fun n(k: String) = (m[k] as? Number)?.toLong() ?: 0L
            return SpendTotals(
                calls = n("calls"),
                costUsd = (m["cost_usd"] as? Number)?.toDouble() ?: 0.0,
                unknownCostCalls = n("unknown_cost_calls"),
                tokens = n("input_tokens") + n("output_tokens") + n("reasoning_tokens"),
            )
        }

        private fun map(value: Any?): Map<*, *> = value as? Map<*, *> ?: emptyMap<Any, Any>()

        private fun list(value: Any?): List<*> = value as? List<*> ?: emptyList<Any>()

        private fun text(value: Any?): String = value as? String ?: ""
    }
}
