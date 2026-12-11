package com.modelmistress.core.misty

import com.modelmistress.core.json.Json
import com.modelmistress.core.tools.ToolClass
import com.modelmistress.core.tools.ToolSpec

/** Proposes one tool call for a question. The Needle model writes the raw JSON that [MistyReflexProposal.parse] reads. */
fun interface MistyReflex {
    fun propose(input: String, toolsJson: String): String
}

/** A Needle proposal. [confidence] is the model's own score; a proposal below [MIN_CONFIDENCE] never runs. */
data class MistyReflexProposal(val name: String, val arguments: Map<String, String>, val confidence: Double) {
    companion object {
        /** The least confidence a proposal needs before it runs. */
        const val MIN_CONFIDENCE = 0.10

        /** Reads `{"function_calls":[{"name":...,"arguments":{...}}],"confidence":0.7}`. Anything else is null. */
        fun parse(raw: String): MistyReflexProposal? {
            val fields = runCatching { Json.parse(raw) as? Map<*, *> }.getOrNull() ?: return null
            val call = (fields["function_calls"] as? List<*>)?.firstOrNull() as? Map<*, *> ?: return null
            val name = (call["name"] as? String)?.trim()?.takeIf { it.isNotEmpty() } ?: return null
            val arguments = (call["arguments"] as? Map<*, *>).orEmpty().entries.associate { (key, value) ->
                key.toString() to (value?.toString() ?: "")
            }
            val confidence = (fields["confidence"] as? Number)?.toDouble() ?: 0.0
            return MistyReflexProposal(name, arguments, confidence)
        }
    }
}

/** The tool schemas in the JSON shape the Needle runtime reads: name, description, and an object of typed parameters. */
internal fun toolsJsonFor(specs: List<ToolSpec>): String = Json.write(
    specs.map { spec ->
        mapOf(
            "name" to spec.name,
            "description" to spec.description,
            "parameters" to mapOf(
                "type" to "object",
                "properties" to spec.parameters.associate { parameter ->
                    parameter.name to mapOf("type" to "string", "description" to parameter.description)
                },
                "required" to spec.parameters.filter { it.required }.map { it.name },
            ),
        )
    },
)

private val NEEDLE_STOP = setOf("the", "and", "for", "with", "this", "that", "show", "what", "how", "can", "you", "please")

/**
 * The tools Needle is shown. At most [cap] tools that only read, the ones that share words with [question] first.
 * A tool that changes something stays with the chat model. Ranking uses the tool's own name and description, so a
 * tool added later needs no new case.
 */
internal fun specsForNeedle(question: String, specs: List<ToolSpec>, cap: Int = 8): List<ToolSpec> {
    val words = question.lowercase().split(Regex("[^a-z0-9]+")).filter { it.length > 2 && it !in NEEDLE_STOP }
    fun overlap(spec: ToolSpec): Int {
        val name = spec.name.replace('_', ' ').lowercase()
        val parts = name.split(' ')
        val desc = spec.description.lowercase()
        return words.sumOf { word ->
            when {
                parts.any { it == word } -> 3
                name.contains(word) -> 2
                desc.contains(word) -> 1
                else -> 0
            }
        }
    }
    val reads = specs.withIndex().filter { it.value.toolClass == ToolClass.READ }
    val ranked = reads.sortedWith(compareByDescending<IndexedValue<ToolSpec>> { overlap(it.value) }.thenBy { it.index })
    val matched = ranked.filter { overlap(it.value) > 0 }
    return (if (matched.isNotEmpty()) matched else ranked).take(cap).map { it.value }
}
