package com.modelmistress.core.misty

/**
 * A kind of question that needs a tool, and the tools that answer it. A question offers only the tools of the families it
 * points at; a greeting points at none, so it is answered with no tool offered.
 */
enum class ToolFamily(val label: String, val tools: List<String>) {
    TIME("Time and date", listOf("datetime")),
    CALCULATION("Calculator", listOf("calc")),
    FILES_READ("Read files", listOf("fs_list", "fs_read", "fs_search")),
    FILES_CREATE("Create or replace a file", listOf("fs_list", "fs_read", "fs_search", "fs_write")),
    FILES_CHANGE("Change text in a file", listOf("fs_list", "fs_read", "fs_search", "fs_edit")),
    DEVICE("Device status", listOf("device_status")),
    MODELS("Installed models", listOf("models_list")),
    PHONE("Phone control", listOf("app_list", "app_open", "app_install", "open_url", "web_search", "web_fetch", "run_program", "screen_read", "screen_act")),
    SKILLS("Skills and tools", listOf("skill_find", "skill_load", "skill_save", "tool_find", "tool_save", "tool_use")),
    RF_CLUSTER(
        "Wi-Fi, Bluetooth & WearableAI Cluster",
        listOf(
            "rf_scan_wifi_ble",
            "rf_get_summary",
            "cluster_nodes_status",
            "wearable_device_query",
            "wearable_pet_speak",
        ),
    ),
    ARTEX(
        "ARTEX",
        listOf(
            "fs_list",
            "fs_read",
            "fs_search",
            "models_list",
            "artex_status",
            "artex_tasks",
            "artex_task",
            "artex_scope",
            "artex_scope_add",
            "artex_findings",
            "artex_control",
            "artex_task_create",
            "artex_bind_model",
        ),
    ),
}

/**
 * What the wording of one question points at. Computed from the text alone, with no model call. The word lists are
 * heuristics. [MistyRouter] names the reason for each choice, and the owner's feedback can override them.
 */
data class MistyFeatures(
    /** How much the question reads as needing reasoning, 0 to 1. */
    val reasoning: Double,
    /** The tool families the wording points at, in the order they were found. Empty for a question that needs no tool. */
    val families: Set<ToolFamily>,
) {
    companion object {
        private val REASON_WORDS = listOf(
            "prove", "derive", "step by step", "analyze", "analyse", "trade-off", "tradeoff", "compare", "design",
            "architecture", "optimi", "why does", "why is", "explain in depth", "pros and cons", "plan", "strategy",
            "evaluate", "theorem", "complexity", "algorithm", "reason about", "root cause",
        )
        private val TIME_WORDS = Regex("""\b(time|date|clock|weekday|what day)\b""")
        private val CALC_WORDS = Regex("""\b(calculate|calc|compute|sqrt|square root|how much is)\b|\bwhat('s| is) \d""")
        private val ARITHMETIC_WORDS = listOf(
            "calculate", "compute", "percent", "%", "plus", "minus", "divided", "multipl", "square root",
        )
        private val SUM = Regex("""\d+(\.\d+)?(\*|x|×|/|\+|-|times|plus|minus|dividedby)\d+""")
        private val FILE_NOUN = Regex(
            """\b(files?|folders?|director(y|ies)|notes|documents?|workspace|text file)\b|[a-z0-9_-]+\.(txt|md|csv|json|log)\b""",
        )
        /** Words that ask for text in an existing file to change: fs_edit, which replaces one exact piece of text. */
        private val CHANGE_VERB = Regex("""\b(change|replace|edit|update|fix|modify|rename|correct|append|insert|add)\b""")

        /** Words that ask for a file to be made or replaced whole: fs_write. */
        private val CREATE_VERB = Regex("""\b(write|save|create|make|new|overwrite|rewrite)\b""")
        private val DEVICE_WORDS = Regex("""\b(memory|ram|storage|battery|needle|free space|device status)\b""")
        private val MODEL_WORD = Regex("""\bmodels?\b""")
        private val MODEL_ASK = Regex("""\b(which|what|list|installed|available|have|loaded)\b""")
        /** ARTEX, not the ordinary words "findings" or "scope" (those sit inside other questions). */
        private val ARTEX_WORDS = Regex("""\b(artex|targetless)\b|target gate|in-scope|in scope|scope_empty""")
        /** Passive Wi-Fi/BLE (AetherScan), paired wearable devices (Wio/ARP-2040), and Cluster Mesh queries. */
        private val RF_CLUSTER_WORDS = Regex(
            """\b(wi-?fi|bluetooth|ble|ssid|bssid|rssi|aetherscan|channels?|congestion|beacons?|sniff(ing|er)?|rf|wireless|trackers?|airtags?|evil[- ]?twin|wio|arp-?2040|wearables?|cluster|mesh|paired|nodes?|nori|pet|sensors?)\b""",
        )
        /** A fold question that is a plan, not one lookup. Needle stays off those. */
        /** Skills, and asking for a new tool (on the phone a new tool is written as a skill). */
        private val SKILL_WORDS = Regex("""\bskills?\b|\b(new|make|write|create|build|save)\b.{0,12}\btool\b|\b(tool|skill)_(find|load|save|use)\b""")
        /** Opening, installing or running things, the screen, and the web. */
        private val PHONE_WORDS = Regex("""\b(open|launch|install|uninstall|browse|website|web page|webpage|web search|url|https?|search the web|search online|look up online|on the web|internet|command|shell|screen|tap|click|scroll|apps?|application)\b""")
        private val PLAN_WORDS = Regex("""\b(then|after|also|create|bind|pause|resume)\b""")

        /** Questions longer than this many tokens count as long for reasoning. */
        private const val LONG_TOKENS = 400

        fun of(text: String): MistyFeatures {
            val lower = text.trim().lowercase()
            val tokens = text.length / 4 + 1
            val families = linkedSetOf<ToolFamily>()
            if (TIME_WORDS.containsMatchIn(lower)) families += ToolFamily.TIME
            if (isArithmetic(lower) || CALC_WORDS.containsMatchIn(lower)) families += ToolFamily.CALCULATION
            val fileWords = FILE_NOUN.containsMatchIn(lower)
            if (fileWords) families += ToolFamily.FILES_READ
            if (fileWords && CHANGE_VERB.containsMatchIn(lower)) families += ToolFamily.FILES_CHANGE
            if (fileWords && CREATE_VERB.containsMatchIn(lower)) families += ToolFamily.FILES_CREATE
            if (DEVICE_WORDS.containsMatchIn(lower)) families += ToolFamily.DEVICE
            if (MODEL_WORD.containsMatchIn(lower) && MODEL_ASK.containsMatchIn(lower)) families += ToolFamily.MODELS
            if (PHONE_WORDS.containsMatchIn(lower)) families += ToolFamily.PHONE
            if (SKILL_WORDS.containsMatchIn(lower)) families += ToolFamily.SKILLS
            if (ARTEX_WORDS.containsMatchIn(lower)) families += ToolFamily.ARTEX
            if (RF_CLUSTER_WORDS.containsMatchIn(lower)) families += ToolFamily.RF_CLUSTER
            var reasoning = (score(lower, REASON_WORDS, 0.35) + if (tokens > LONG_TOKENS) 0.2 else 0.0)
                .coerceAtMost(1.0)
            if (families.contains(ToolFamily.ARTEX) &&
                (PLAN_WORDS.containsMatchIn(lower) || tokens > 80)
            ) {
                reasoning = reasoning.coerceAtLeast(0.35)
            }
            return MistyFeatures(reasoning = reasoning, families = families)
        }

        fun isArithmetic(text: String): Boolean {
            val lower = text.lowercase()
            return ARITHMETIC_WORDS.any { lower.contains(it) } ||
                SUM.containsMatchIn(lower.filter { !it.isWhitespace() })
        }

        private fun score(text: String, words: List<String>, perHit: Double): Double =
            (words.count { text.contains(it) } * perHit).coerceAtMost(1.0)
    }
}
