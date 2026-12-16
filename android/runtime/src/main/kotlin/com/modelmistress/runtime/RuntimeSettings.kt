package com.modelmistress.runtime

import android.content.Context
import android.util.Base64
import com.modelmistress.core.tools.DeviceControl
import com.modelmistress.core.tools.FileWrites
import com.modelmistress.core.tools.ToolUse
import com.modelmistress.engine.ExpertOptions
import com.modelmistress.engine.PagedExperts
import java.security.SecureRandom

/** The owner's settings for the local server and the models, kept on this device only. */
class RuntimeSettings(context: Context) {
    private val prefs = context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE)

    var port: Int
        get() = prefs.getInt(KEY_PORT, DEFAULT_PORT).takeIf { it in 1..65535 } ?: DEFAULT_PORT
        set(value) {
            prefs.edit().putInt(KEY_PORT, value.coerceIn(1, 65535)).apply()
        }

    /** Off: only apps on this device can reach the server. On: other devices on the network can, with the key. */
    var allowNetwork: Boolean
        get() = prefs.getBoolean(KEY_ALLOW_NETWORK, false)
        set(value) {
            prefs.edit().putBoolean(KEY_ALLOW_NETWORK, value).apply()
        }

    /** The bearer token every request except health must send. It is created on first use. */
    val apiKey: String
        get() = prefs.getString(KEY_API_KEY, null) ?: rotateApiKey()

    fun rotateApiKey(): String {
        val bytes = ByteArray(KEY_BYTES).also { SecureRandom().nextBytes(it) }
        val key = Base64.encodeToString(bytes, Base64.URL_SAFE or Base64.NO_WRAP or Base64.NO_PADDING)
        prefs.edit().putString(KEY_API_KEY, key).apply()
        return key
    }

    /** Tokens of context each model is loaded with. Larger uses more memory. */
    var contextTokens: Int
        get() = prefs.getInt(KEY_CONTEXT, DEFAULT_CONTEXT).coerceIn(256, 8192)
        set(value) {
            prefs.edit().putInt(KEY_CONTEXT, value.coerceIn(256, 8192)).apply()
        }

    /** CPU threads llama.cpp uses for a reply. */
    var threads: Int
        get() = prefs.getInt(KEY_THREADS, defaultThreads()).coerceIn(1, 8)
        set(value) {
            prefs.edit().putInt(KEY_THREADS, value.coerceIn(1, 8)).apply()
        }

    /** Mixture-of-experts models: read experts from the file as needed. */
    var pagedExperts: PagedExperts
        get() = enumSetting(KEY_PAGED_EXPERTS, PagedExperts.AUTO)
        set(value) {
            prefs.edit().putString(KEY_PAGED_EXPERTS, value.name).apply()
        }

    /** Memory for paged experts in MiB; 0 takes what the device has free. */
    var expertBudgetMiB: Int
        get() = prefs.getInt(KEY_EXPERT_BUDGET, 0).coerceIn(0, 16384)
        set(value) {
            prefs.edit().putInt(KEY_EXPERT_BUDGET, value.coerceIn(0, 16384)).apply()
        }

    /** Whether llama.cpp may repack a mixture-of-experts model's weights. It copies them all into memory. */
    var repackExperts: Boolean
        get() = prefs.getBoolean(KEY_REPACK_EXPERTS, false)
        set(value) {
            prefs.edit().putBoolean(KEY_REPACK_EXPERTS, value).apply()
        }

    val expertOptions: ExpertOptions get() = ExpertOptions(pagedExperts, expertBudgetMiB, repackExperts)

    /** The model that answers when a request names none, or names "auto". */
    var defaultModelId: String?
        get() = prefs.getString(KEY_DEFAULT_MODEL, null)
        set(value) {
            prefs.edit().putString(KEY_DEFAULT_MODEL, value).apply()
        }

    /**
     * A Hugging Face token, needed only for gated or private repos. It stays on this device, in plain text, like the peer
     * keys do. Blank means none.
     */
    var hfToken: String?
        get() = prefs.getString(KEY_HF_TOKEN, null)?.takeIf { it.isNotBlank() }
        set(value) {
            prefs.edit().putString(KEY_HF_TOKEN, value?.trim()?.takeIf { it.isNotEmpty() }).apply()
        }

    /** Off: chats go straight to the chat model. On: chats go through Misty, with the owner's tools. */
    var mistyEnabled: Boolean
        get() = prefs.getBoolean(KEY_MISTY_ENABLED, false)
        set(value) {
            prefs.edit().putBoolean(KEY_MISTY_ENABLED, value).apply()
        }

    /** Whether Needle gets a first try at an obvious tool call. It only runs when Misty is on and Needle is installed. */
    var mistyReflex: Boolean
        get() = prefs.getBoolean(KEY_MISTY_REFLEX, true)
        set(value) {
            prefs.edit().putBoolean(KEY_MISTY_REFLEX, value).apply()
        }

    /**
     * Whether the chat's tools are used at all. Off: none. On: reading runs at once, a file change asks first. Full auto: every
     * tool runs at once, file changes included, when [fileWrites] allows them.
     */
    var toolUse: ToolUse
        get() = enumSetting(KEY_TOOL_USE, ToolUse.ON)
        set(value) {
            prefs.edit().putString(KEY_TOOL_USE, value.name).apply()
        }

    /**
     * Whether the chat may change files in its sandbox. Off: no writes. On: each write asks. Full auto: writes run at once, while
     * [toolUse] is full auto too. A setting saved by an earlier version, where Misty asked before writes, maps onto this.
     */
    var fileWrites: FileWrites
        get() {
            if (prefs.contains(KEY_FILE_WRITES)) return enumSetting(KEY_FILE_WRITES, FileWrites.ON)
            return if (prefs.getBoolean(KEY_MISTY_ASK_WRITE, true)) FileWrites.ON else FileWrites.OFF
        }
        set(value) {
            prefs.edit().putString(KEY_FILE_WRITES, value.name).apply()
        }

    /** The model folders the owner allowed, as the system folder picker's tree addresses. Read only; the files are never copied. */
    var modelFolders: List<String>
        get() = (prefs.getString(KEY_MODEL_FOLDERS, null) ?: "").split('\n').filter { it.isNotBlank() }
        set(value) {
            prefs.edit().putString(KEY_MODEL_FOLDERS, value.distinct().joinToString("\n")).apply()
        }

    /** Whether the model may run programs, open and install apps, read the screen and use the web. Each call asks by default. */
    var deviceControl: DeviceControl
        get() = enumSetting(KEY_DEVICE_CONTROL, DeviceControl.ASK)
        set(value) {
            prefs.edit().putString(KEY_DEVICE_CONTROL, value.name).apply()
        }

    /**
     * The ARTEX engine this phone may call, plain HTTP only. Blank means the ARTEX tools are not offered. This is not
     * a desktop hub address and not an owner token.
     */
    var artexUrl: String?
        get() = prefs.getString(KEY_ARTEX_URL, null)?.trim()?.takeIf { it.isNotEmpty() }
        set(value) {
            prefs.edit().putString(KEY_ARTEX_URL, value?.trim()?.takeIf { it.isNotEmpty() }).apply()
        }

    /**
     * The ARTEX session token. It stays on this device, in plain text, like the Hugging Face token. It is not the
     * desktop hub's owner token and not a peer key.
     */
    var artexToken: String?
        get() = prefs.getString(KEY_ARTEX_TOKEN, null)?.takeIf { it.isNotBlank() }
        set(value) {
            prefs.edit().putString(KEY_ARTEX_TOKEN, value?.trim()?.takeIf { it.isNotEmpty() }).apply()
        }

    private inline fun <reified T : Enum<T>> enumSetting(key: String, default: T): T =
        prefs.getString(key, null)?.let { stored -> enumValues<T>().firstOrNull { it.name == stored } } ?: default

    companion object {
        const val DEFAULT_PORT = 8080
        const val DEFAULT_CONTEXT = 2048

        private const val PREFERENCES = "modelmistress"
        private const val KEY_PORT = "port"
        private const val KEY_ALLOW_NETWORK = "allow_network"
        private const val KEY_API_KEY = "api_key"
        private const val KEY_CONTEXT = "context_tokens"
        private const val KEY_THREADS = "threads"
        private const val KEY_DEFAULT_MODEL = "default_model"
        private const val KEY_PAGED_EXPERTS = "paged_experts"
        private const val KEY_EXPERT_BUDGET = "expert_budget_mib"
        private const val KEY_REPACK_EXPERTS = "repack_experts"
        private const val KEY_HF_TOKEN = "hf_token"
        private const val KEY_MISTY_ENABLED = "misty_enabled"
        private const val KEY_MISTY_REFLEX = "misty_reflex"
        private const val KEY_MISTY_ASK_WRITE = "misty_ask_write"
        private const val KEY_TOOL_USE = "tool_use"
        private const val KEY_FILE_WRITES = "file_writes"
        private const val KEY_DEVICE_CONTROL = "device_control"
        private const val KEY_MODEL_FOLDERS = "model_folders"
        private const val KEY_ARTEX_URL = "artex_url"
        private const val KEY_ARTEX_TOKEN = "artex_token"
        private const val KEY_BYTES = 24

        private fun defaultThreads(): Int = (java.lang.Runtime.getRuntime().availableProcessors() - 1).coerceIn(1, 4)
    }
}
