package com.modelmistress.runtime

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import com.modelmistress.core.remote.HubAdmin
import com.modelmistress.core.remote.HubFile
import com.modelmistress.core.remote.HubJob
import com.modelmistress.core.remote.HubModel
import com.modelmistress.core.remote.HubProvider
import com.modelmistress.core.remote.HubProviders
import com.modelmistress.core.remote.HubSearchHit
import com.modelmistress.core.remote.HubUse
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

private class HubState(
    val status: String,
    val models: List<HubModel>,
    val providers: HubProviders,
    val jobs: List<HubJob>,
    val defaultModel: String?,
    val usage: Pair<List<HubUse>, List<HubUse>>,
)

/** How many rows of a long list are drawn; the filter finds the rest. */
private const val SHOWN_ROWS = 30

/**
 * A paired desktop's models and cloud providers, managed from this phone. The desktop answers only for a key its owner
 * let manage it, and API keys typed here go to the desktop and are not kept on the phone.
 */
@Composable
fun HubAdminPanel(admin: HubAdmin, modifier: Modifier = Modifier) {
    val scope = rememberCoroutineScope()
    var state by remember(admin) { mutableStateOf<HubState?>(null) }
    var error by remember(admin) { mutableStateOf<String?>(null) }
    var notice by remember(admin) { mutableStateOf<String?>(null) }
    var busy by remember(admin) { mutableStateOf(false) }
    var confirm by remember { mutableStateOf<Pair<String, (HubAdmin) -> Unit>?>(null) }

    /** Does [work] off the main thread, then reads the hub again, so the screen shows what the hub has. */
    fun run(done: String? = null, work: (HubAdmin) -> Unit = {}) {
        if (busy) return
        busy = true
        error = null
        notice = null
        scope.launch {
            withContext(Dispatchers.IO) {
                try {
                    work(admin)
                    notice = done
                } catch (problem: RuntimeException) {
                    error = problem.message
                }
                try {
                    state = HubState(
                        admin.status(),
                        admin.models(),
                        admin.providers(),
                        admin.jobs(),
                        admin.defaultModel(),
                        admin.usage(),
                    )
                } catch (problem: RuntimeException) {
                    if (error == null) error = problem.message
                }
            }
            busy = false
        }
    }

    LaunchedEffect(admin) { run() }

    Column(modifier = modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text(state?.status ?: "", style = MaterialTheme.typography.bodySmall, modifier = Modifier.weight(1f))
            TextButton(enabled = !busy, onClick = { run() }) { Text(if (busy) "Working…" else "Refresh") }
        }
        error?.let { Text(it, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall) }
        notice?.let { Text(it, style = MaterialTheme.typography.bodySmall) }
        val s = state ?: return@Column

        val ask: (String, (HubAdmin) -> Unit) -> Unit = { question, work -> confirm = question to work }
        val act: (String?, (HubAdmin) -> Unit) -> Unit = { done, work -> run(done, work) }

        LocalModels(s.models.filter { !it.cloud }, busy, act, ask)
        HorizontalDivider()
        Downloads(admin, s.jobs, busy, act)
        HorizontalDivider()
        CloudProviders(s.providers, busy, act, ask)
        HorizontalDivider()
        DefaultModel(s.models, s.defaultModel, busy, act)
        HorizontalDivider()
        Usage(s.usage)
    }

    confirm?.let { (question, work) ->
        AlertDialog(
            onDismissRequest = { confirm = null },
            title = { Text("Are you sure?") },
            text = { Text(question) },
            confirmButton = {
                TextButton(onClick = {
                    confirm = null
                    run(null, work)
                }) { Text("Yes") }
            },
            dismissButton = { TextButton(onClick = { confirm = null }) { Text("Cancel") } },
        )
    }
}

@Composable
private fun Heading(text: String) = Text(text, style = MaterialTheme.typography.titleSmall)

@Composable
private fun Field(value: String, label: String, secret: Boolean = false, onChange: (String) -> Unit) {
    OutlinedTextField(
        value = value,
        onValueChange = onChange,
        label = { Text(label) },
        singleLine = true,
        visualTransformation = if (secret) PasswordVisualTransformation() else androidx.compose.ui.text.input.VisualTransformation.None,
        modifier = Modifier.fillMaxWidth(),
    )
}

@Composable
private fun LocalModels(
    models: List<HubModel>,
    busy: Boolean,
    act: (String?, (HubAdmin) -> Unit) -> Unit,
    ask: (String, (HubAdmin) -> Unit) -> Unit,
) {
    var filter by remember { mutableStateOf("") }
    Heading("Models on the desktop (${models.size})")
    if (models.size > SHOWN_ROWS) Field(filter, "Find a model") { filter = it }
    val matching = models.filter { it.id.contains(filter.trim(), ignoreCase = true) }.sortedByDescending { it.loaded }
    matching.take(SHOWN_ROWS).forEach { m ->
        Column {
            Text(m.id, style = MaterialTheme.typography.labelLarge)
            Text(
                (m.sizeGb?.let { "$it GB" } ?: "size unknown") + if (m.loaded) " · loaded" else "",
                style = MaterialTheme.typography.bodySmall,
            )
            Row {
                if (m.loaded) {
                    TextButton(enabled = !busy, onClick = { act("Unloaded ${m.id}.") { it.unload(m.id) } }) { Text("Unload") }
                } else {
                    TextButton(enabled = !busy, onClick = { act("Loaded ${m.id}.") { it.load(m.id) } }) { Text("Load") }
                }
                if (m.deletable) {
                    TextButton(enabled = !busy, onClick = {
                        ask("Delete ${m.id} from the desktop's disk?") { it.delete(m.id) }
                    }) { Text("Delete") }
                }
            }
        }
    }
    if (matching.size > SHOWN_ROWS) Text("${matching.size - SHOWN_ROWS} more; type to find them.", style = MaterialTheme.typography.bodySmall)
}

@Composable
private fun Downloads(admin: HubAdmin, jobs: List<HubJob>, busy: Boolean, act: (String?, (HubAdmin) -> Unit) -> Unit) {
    val scope = rememberCoroutineScope()
    var query by remember { mutableStateOf("") }
    var hits by remember { mutableStateOf<List<HubSearchHit>>(emptyList()) }
    var repo by remember { mutableStateOf("") }
    var files by remember { mutableStateOf<List<HubFile>>(emptyList()) }
    var problem by remember { mutableStateOf<String?>(null) }

    fun look(work: suspend () -> Unit) {
        problem = null
        scope.launch {
            try {
                work()
            } catch (error: RuntimeException) {
                problem = error.message
            }
        }
    }

    Heading("Download to the desktop")
    Field(query, "Search Hugging Face, or a name such as org/repo:Q4_K_M") { query = it }
    Row {
        TextButton(enabled = query.isNotBlank(), onClick = {
            val wanted = query.trim()
            look {
                hits = withContext(Dispatchers.IO) { admin.search(wanted) }
                repo = ""
                if (hits.isEmpty()) problem = "Nothing found."
            }
        }) { Text("Search") }
        TextButton(enabled = !busy && query.isNotBlank(), onClick = {
            val name = query.trim()
            act("Download started.") { it.pull(name) }
        }) { Text("Download by name") }
    }
    problem?.let { Text(it, style = MaterialTheme.typography.bodySmall) }
    hits.take(10).forEach { hit ->
        TextButton(onClick = {
            look {
                files = withContext(Dispatchers.IO) { admin.files(hit.repo) }
                repo = hit.repo
            }
        }) { Text("${hit.repo} (${hit.downloads} downloads)") }
        if (repo == hit.repo) {
            files.forEach { f ->
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("${f.file} · ${f.sizeGb} GB", style = MaterialTheme.typography.bodySmall, modifier = Modifier.weight(1f))
                    TextButton(enabled = !busy, onClick = {
                        act("Download started.") { it.pull(f.pull, f.file) }
                    }) { Text("Download") }
                }
            }
        }
    }
    jobs.filter { it.status != "done" }.forEach { job ->
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text(
                "${job.model}: ${job.status} ${job.percent}% ${job.message}",
                style = MaterialTheme.typography.bodySmall,
                modifier = Modifier.weight(1f),
            )
            if (job.status == "running") {
                TextButton(enabled = !busy, onClick = { act(null) { it.cancelJob(job.id) } }) { Text("Stop") }
            } else {
                TextButton(enabled = !busy, onClick = { act(null) { it.restartJob(job.id) } }) { Text("Again") }
            }
        }
    }
}

@Composable
private fun CloudProviders(
    providers: HubProviders,
    busy: Boolean,
    act: (String?, (HubAdmin) -> Unit) -> Unit,
    ask: (String, (HubAdmin) -> Unit) -> Unit,
) {
    var customId by remember { mutableStateOf("") }
    var customUrl by remember { mutableStateOf("") }

    Heading("Cloud providers")
    providers.providers.forEach { Provider(it, busy, act, ask) }

    Text("Add a provider", style = MaterialTheme.typography.labelLarge)
    providers.presets.filter { preset -> providers.providers.none { it.id == preset.first } }.forEach { (id, name) ->
        TextButton(enabled = !busy, onClick = { act("Added $name. Now save its API key.") { it.saveProvider(id) } }) {
            Text("Add $name")
        }
    }
    Field(customId, "Another provider: short id") { customId = it }
    Field(customUrl, "Its https address, ending in /v1") { customUrl = it }
    Button(enabled = !busy && customId.isNotBlank() && customUrl.isNotBlank(), onClick = {
        val id = customId.trim()
        val url = customUrl.trim()
        customId = ""
        customUrl = ""
        act("Added $id. Now save its API key.") { it.saveProvider(id, baseUrl = url) }
    }) { Text("Add provider") }
}

@Composable
private fun Provider(
    p: HubProvider,
    busy: Boolean,
    act: (String?, (HubAdmin) -> Unit) -> Unit,
    ask: (String, (HubAdmin) -> Unit) -> Unit,
) {
    var open by remember(p.id) { mutableStateOf(false) }
    var key by remember(p.id) { mutableStateOf("") }
    var filter by remember(p.id) { mutableStateOf("") }
    var typed by remember(p.id) { mutableStateOf("") }

    Row(verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f)) {
            Text(p.name, style = MaterialTheme.typography.labelLarge)
            Text(
                (if (p.hasKey) "Key saved" else "No key") + " · ${p.models.count { it.shown }} of ${p.models.size} models on",
                style = MaterialTheme.typography.bodySmall,
            )
        }
        Switch(checked = p.shown, enabled = !busy, onCheckedChange = { on -> act(null) { it.showProvider(p.id, on) } })
    }
    TextButton(onClick = { open = !open }) { Text(if (open) "Close ${p.name}" else "Set up ${p.name}") }
    if (!open) return

    Field(key, if (p.hasKey) "New API key (replaces the saved one)" else "API key", secret = true) { key = it }
    Row {
        TextButton(enabled = !busy && key.isNotBlank(), onClick = {
            val value = key.trim()
            key = ""
            act("Key saved on the desktop.") {
                it.setKey(p.id, value)
                it.refreshProvider(p.id)
            }
        }) { Text("Save key") }
        if (p.hasKey) {
            TextButton(enabled = !busy, onClick = { ask("Forget the API key of ${p.name}?") { it.setKey(p.id, "") } }) {
                Text("Forget key")
            }
            TextButton(enabled = !busy, onClick = { act("Models fetched.") { it.refreshProvider(p.id) } }) {
                Text("Fetch models")
            }
        }
    }
    if (p.models.size > SHOWN_ROWS) Field(filter, "Find a model") { filter = it }
    val matching = p.models.filter { it.name.contains(filter.trim(), ignoreCase = true) }.sortedByDescending { it.shown }
    matching.take(SHOWN_ROWS).forEach { m ->
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text(m.name, style = MaterialTheme.typography.bodySmall, modifier = Modifier.weight(1f))
            Switch(checked = m.shown, enabled = !busy && p.shown, onCheckedChange = { on -> act(null) { it.showModel(m.id, on) } })
        }
    }
    if (matching.size > SHOWN_ROWS) Text("${matching.size - SHOWN_ROWS} more; type to find them.", style = MaterialTheme.typography.bodySmall)
    Field(typed, "Add a model by name") { typed = it }
    Row {
        TextButton(enabled = !busy && typed.isNotBlank(), onClick = {
            val name = typed.trim()
            typed = ""
            act(null) { it.saveProvider(p.id, model = name) }
        }) { Text("Add model") }
        TextButton(enabled = !busy, onClick = {
            ask("Remove ${p.name} and its saved key from the desktop?") { it.removeProvider(p.id) }
        }) { Text("Remove provider") }
    }
}

@Composable
private fun DefaultModel(
    models: List<HubModel>,
    current: String?,
    busy: Boolean,
    act: (String?, (HubAdmin) -> Unit) -> Unit,
) {
    var open by remember { mutableStateOf(false) }
    Heading("Default model")
    Text(
        "Answers a request that names no model: ${current ?: "none chosen"}",
        style = MaterialTheme.typography.bodySmall,
    )
    TextButton(onClick = { open = !open }) { Text(if (open) "Close" else "Change") }
    if (!open) return
    val choices = listOf(null to "None", "auto" to "auto (the router picks for each message)") +
        models.filter { it.shown }.map { it.id to it.id }
    choices.forEach { (id, label) ->
        Row(verticalAlignment = Alignment.CenterVertically) {
            RadioButton(selected = current == id, enabled = !busy, onClick = { act(null) { it.setDefaultModel(id) } })
            Text(label, style = MaterialTheme.typography.bodySmall)
        }
    }
}

@Composable
private fun Usage(usage: Pair<List<HubUse>, List<HubUse>>) {
    val (models, keys) = usage
    Heading("Usage since the hub started")
    if (models.isEmpty() && keys.isEmpty()) Text("Nothing used yet.", style = MaterialTheme.typography.bodySmall)
    models.forEach { Use(it) }
    if (keys.isNotEmpty()) Text("By key", style = MaterialTheme.typography.labelLarge)
    keys.forEach { Use(it) }
}

@Composable
private fun Use(use: HubUse) = Text(
    "${use.name}: ${use.requests} requests, ${use.tokens} tokens" + if (use.errors > 0) ", ${use.errors} errors" else "",
    style = MaterialTheme.typography.bodySmall,
)
