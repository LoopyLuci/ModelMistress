package com.modelmistress.core.misty

/**
 * Picks Misty's default on-device model. When the owner explicitly saved a default model that is installed, that choice
 * wins. Otherwise Misty prefers the optimal on-device omni-v7 tier (2gb -> 1gb -> 500mb -> any omni-v7) before falling
 * back to the first available model.
 */
object MistyDefaultModel {
    const val PREFERRED_MOBILE_TIER_ID = "omni-v7-tier-2gb-omni-v7-prune24L-Q4_K_M"

    private val TIER_PREFERENCE = listOf(
        PREFERRED_MOBILE_TIER_ID,
        "omni-v7-tier-2gb",
        "omni-v7-tier-1gb",
        "omni-v7-tier-500mb",
        "omni-v7",
    )

    fun pickDefault(availableIds: List<String>, configuredId: String?): String? {
        if (availableIds.isEmpty()) return null
        val saved = configuredId?.trim()?.takeIf { it.isNotEmpty() }
        if (saved != null && saved in availableIds) return saved
        for (prefix in TIER_PREFERENCE) {
            val exact = availableIds.firstOrNull { it.equals(prefix, ignoreCase = true) }
            if (exact != null) return exact
            val partial = availableIds.firstOrNull { it.lowercase().contains(prefix.lowercase()) }
            if (partial != null) return partial
        }
        return availableIds.firstOrNull()
    }
}
