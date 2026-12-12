package com.modelmistress.core.models

import com.modelmistress.core.gguf.GgufScan

/**
 * What a GGUF file's header and tensor table say about whether the phone can chat with it. The check runs before the
 * model is loaded, so the owner reads a reason in words and not a native load error.
 */
data class ModelCheck(val problem: String?, val notes: List<String>) {
    val usable: Boolean get() = problem == null

    companion object {
        /** The highest ggml type number that stock llama.cpp reads. Higher numbers are private additions of some makers. */
        const val LAST_STOCK_TYPE = 43

        /** Names for the two private types Rigel reads on the desktop (Synchopate fractal_64 and vq3_64). */
        private val PRIVATE_TYPES = mapOf(44 to "fractal_64", 45 to "vq3_64")

        fun of(scan: GgufScan): ModelCheck {
            val arch = scan.info.architecture
            val notes = mutableListOf<String>()
            val private = scan.tensors.map { it.type }.filter { it > LAST_STOCK_TYPE }.toSortedSet()
            if (private.isNotEmpty()) {
                val names = private.joinToString(", ") { type ->
                    PRIVATE_TYPES[type]?.let { "type $type ($it)" } ?: "type $type"
                }
                return ModelCheck(
                    "This file uses the tensor $names, which the phone's engine does not read. " +
                        "The desktop hub can serve it with Rigel.",
                    notes,
                )
            }
            val nextn = (scan.info.metadata["$arch.nextn_predict_layers"] as? Number)?.toInt() ?: 0
            val blocks = scan.info.blockCount ?: 0
            val layerNumbers = scan.tensors.mapNotNull { BLOCK.find(it.name)?.groupValues?.get(1)?.toIntOrNull() }.toSortedSet()
            if (nextn > 0 && layerNumbers.isNotEmpty() && layerNumbers.first() >= blocks - nextn) {
                return ModelCheck(
                    "This is a speculative-decoding drafter (only the last $nextn of $blocks blocks), not a chat model. " +
                        "It needs its main model beside it.",
                    notes,
                )
            }
            if (scan.tensors.none { it.name == "token_embd.weight" } && layerNumbers.isEmpty()) {
                notes += "No token embedding found; this may be an adapter or a projector, not a chat model."
            }
            return ModelCheck(null, notes)
        }

        private val BLOCK = Regex("""^blk\.(\d+)\.""")
    }
}
