package com.modelmistress.core.models

/** The model files this app loads, told apart by their extension. */
enum class ModelFormat(val extension: String) {
    /** GGUF models, run by llama.cpp. */
    GGUF(".gguf"),

    /** LiteRT-LM models, run by Google's LiteRT-LM runtime. */
    LITERT_LM(".litertlm"),
    ;

    companion object {
        /** The format of a file named [fileName], or null when its extension is not one this app loads. */
        fun of(fileName: String): ModelFormat? = entries.firstOrNull { fileName.endsWith(it.extension) }

        /** The id a model file gets: its name without the extension, with anything but letters, digits, dot, dash and underscore made a dash. */
        fun idOf(fileName: String): String {
            val stem = of(fileName)?.let { fileName.removeSuffix(it.extension) } ?: fileName
            return stem.replace(Regex("[^A-Za-z0-9._-]+"), "-").trim('-', '.').take(64)
        }
    }
}
