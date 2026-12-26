package com.modelmistress.core.chat

import com.modelmistress.core.misty.MistyDefaultModel

/** Picks the model that answers a request. A missing model name or "auto" means the default model. */
class ModelRouter(private val catalog: ModelCatalog) {
    data class Route(val modelId: String, val backend: ChatBackend)

    fun models(): List<ModelInfo> = catalog.models()

    fun resolve(requested: String?): Route {
        val wanted = requested?.trim().orEmpty()
        val models = catalog.models()
        if (models.isEmpty()) {
            throw ApiException(
                503,
                "no_models",
                "No models are installed on this device. Import a GGUF model in the app first.",
            )
        }
        val id = if (wanted.isEmpty() || wanted.equals(AUTO, ignoreCase = true) || wanted.equals(MISTY, ignoreCase = true)) {
            defaultOrFirst(models)
        } else {
            wanted
        }
        val backend = catalog.backend(id)
            ?: throw ApiException(404, "model_not_found", "The model '$id' is not installed on this device.")
        return Route(id, backend)
    }

    private fun defaultOrFirst(models: List<ModelInfo>): String =
        MistyDefaultModel.pickDefault(models.map { it.id }, catalog.defaultModelId()) ?: models.first().id

    companion object {
        const val AUTO = "auto"
        const val MISTY = "misty"
    }
}
