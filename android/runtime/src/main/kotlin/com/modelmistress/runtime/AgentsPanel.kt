package com.modelmistress.runtime

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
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
import androidx.compose.ui.unit.dp
import com.modelmistress.core.remote.AgentProject
import com.modelmistress.core.remote.AgentSetting
import com.modelmistress.core.remote.AgentSettings
import com.modelmistress.core.remote.AgentTask
import com.modelmistress.core.remote.AgentsAdmin
import com.modelmistress.core.remote.AgentsStatus
import com.modelmistress.core.remote.ModelPrice
import com.modelmistress.core.remote.PrivacyDefaults
import com.modelmistress.core.remote.SandboxInfo
import com.modelmistress.core.remote.SandboxProbe
import com.modelmistress.core.remote.SpendLimits
import com.modelmistress.core.remote.SpendTotals
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

private class AgentsState(
    val status: AgentsStatus,
    val settings: AgentSettings,
    val sandbox: SandboxInfo,
    val defaults: PrivacyDefaults,
    val projects: List<AgentProject>,
    val limits: SpendLimits,
    val prices: List<ModelPrice>,
    val usage: Pair<SpendTotals, Map<String, SpendTotals>>,
    val tasks: List<AgentTask>,
)

private val PROFILES = listOf("local_only", "trusted", "open")
private val INTERNETS = listOf("none", "allowlist", "read_only_fetch", "open")

/**
 * A paired desktop's orchestrator, managed from this phone: the master and publishing switches (both off on the hub
 * until the owner turns them on), the sandbox, project privacy, spend limits and prices, and the task queue. The desktop
 * answers only for a key its owner let manage it.
 */
@Composable
fun AgentsPanel(admin: AgentsAdmin, modifier: Modifier = Modifier) {
    val scope = rememberCoroutineScope()
    var state by remember(admin) { mutableStateOf<AgentsState?>(null) }
    var error by remember(admin) { mutableStateOf<String?>(null) }
    var notice by remember(admin) { mutableStateOf<String?>(null) }
    var busy by remember(admin) { mutableStateOf(false) }
    var probe by remember(admin) { mutableStateOf<SandboxProbe?>(null) }

    /** Does [work] off the main thread, then reads the hub again, so the screen shows what the hub has. */
    fun run(done: String? = null, work: (AgentsAdmin) -> Unit = {}) {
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
                    state = AgentsState(
                        admin.status(),
                        admin.settings(),
                        admin.sandbox(),
                        admin.defaults(),
                        admin.projects(),
                        admin.limits(),
                        admin.prices(),
                        admin.usage(),
                        admin.tasks(),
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
        val s = state
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text(
                s?.status?.let { statusLine(it) } ?: "",
                style = MaterialTheme.typography.bodySmall,
                modifier = Modifier.weight(1f),
            )
            TextButton(enabled = !busy, onClick = { run() }) { Text(if (busy) "Working…" else "Refresh") }
        }
        error?.let { Text(it, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall) }
        notice?.let { Text(it, style = MaterialTheme.typography.bodySmall) }
        if (s == null) return@Column

        val act: (String?, (AgentsAdmin) -> Unit) -> Unit = { done, work -> run(done, work) }

        Switches(s.settings, busy, act)
        HorizontalDivider()
        Numbers(s.settings, busy, act)
        HorizontalDivider()
        Sandbox(s.sandbox, probe, busy, act) { probe = it }
        HorizontalDivider()
        Privacy(s.defaults, s.projects, busy, act)
        HorizontalDivider()
        Spend(s.limits, s.prices, s.usage, busy, act)
        HorizontalDivider()
        Tasks(s.status, s.tasks, busy, act)
    }
}

private fun statusLine(s: AgentsStatus): String {
    val tasks = s.tasks.entries.joinToString(", ") { "${it.value} ${it.key}" }.ifEmpty { "no tasks" }
    return (if (s.enabled) (if (s.running) "On, queue running" else "On, queue not running") else "Off") +
        (if (s.paused) ", paused" else "") + ", sandbox ${s.sandbox}; $tasks"
}

@Composable
private fun Heading(text: String) = Text(text, style = MaterialTheme.typography.titleSmall)

@Composable
private fun Small(text: String) = Text(text, style = MaterialTheme.typography.bodySmall)

@Composable
private fun Toggle(label: String, help: String, on: Boolean, enabled: Boolean, onChange: (Boolean) -> Unit) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        Column(modifier = Modifier.weight(1f)) {
            Text(label, style = MaterialTheme.typography.bodyMedium)
            if (help.isNotEmpty()) Small(help)
        }
        Switch(checked = on, enabled = enabled, onCheckedChange = onChange)
    }
}

@Composable
private fun Switches(settings: AgentSettings, busy: Boolean, act: (String?, (AgentsAdmin) -> Unit) -> Unit) {
    Heading("Orchestrator")
    AgentSettings.SWITCHES.forEach { item ->
        Toggle(item.label, item.help, settings.flag(item.path), !busy) { on -> act(null) { it.set(item.path, on) } }
    }
    Small("Mode for a task that names none")
    Row(verticalAlignment = Alignment.CenterVertically) {
        AgentSettings.MODES.forEach { mode ->
            RadioButton(
                selected = settings.text("default_mode") == mode,
                enabled = !busy,
                onClick = { act(null) { it.set("default_mode", mode) } },
            )
            Text(mode, style = MaterialTheme.typography.bodySmall)
        }
    }
}

@Composable
private fun NumberRow(item: AgentSetting, current: Long?, busy: Boolean, act: (String?, (AgentsAdmin) -> Unit) -> Unit) {
    var text by remember(current) { mutableStateOf(current?.toString() ?: "") }
    val parsed = text.trim().toLongOrNull()
    // the watchdog alone may be empty (off)
    val valid = if (text.isBlank()) item.path == "watchdog_secs" else parsed != null && parsed > 0
    Row(verticalAlignment = Alignment.CenterVertically) {
        OutlinedTextField(
            value = text,
            onValueChange = { text = it },
            label = { Text(item.label) },
            singleLine = true,
            isError = !valid,
            modifier = Modifier.weight(1f),
        )
        TextButton(
            enabled = !busy && valid && parsed != current,
            onClick = { act("Saved ${item.label}.") { it.set(item.path, parsed) } },
        ) { Text("Save") }
    }
}

@Composable
private fun Numbers(settings: AgentSettings, busy: Boolean, act: (String?, (AgentsAdmin) -> Unit) -> Unit) {
    var open by remember { mutableStateOf(false) }
    Heading("Limits and timing")
    TextButton(onClick = { open = !open }) { Text(if (open) "Close" else "Show") }
    if (!open) return
    AgentSettings.NUMBERS.forEach { NumberRow(it, settings.number(it.path), busy, act) }
}

@Composable
private fun Sandbox(
    info: SandboxInfo,
    probe: SandboxProbe?,
    busy: Boolean,
    act: (String?, (AgentsAdmin) -> Unit) -> Unit,
    onProbe: (SandboxProbe) -> Unit,
) {
    Heading("Sandbox")
    Small("Offered on this machine: ${info.offeredHere.joinToString().ifEmpty { "none" }}. There is no unconfined fallback.")
    info.backends.forEach { backend ->
        Row(verticalAlignment = Alignment.CenterVertically) {
            RadioButton(
                selected = info.backend == backend,
                enabled = !busy,
                onClick = { act(null) { it.setSandbox(backend) } },
            )
            Text(backend, style = MaterialTheme.typography.bodySmall)
        }
    }
    TextButton(enabled = !busy, onClick = { act("Probe finished.") { onProbe(it.probeSandbox()) } }) {
        Text("Probe the sandbox")
    }
    probe?.let { p ->
        Small(if (p.usable) "A backend proved itself." else "No backend passed. ${p.note}")
        p.reports.forEach { Small("${it.backend}: ${if (it.passed) "passed" else "failed"} ${it.detail}") }
    }
}

@Composable
private fun Choice(label: String, options: List<String>, current: String?, enabled: Boolean, onPick: (String?) -> Unit) {
    Small(label)
    Row(verticalAlignment = Alignment.CenterVertically) {
        (listOf<String?>(null) + options).forEach { option ->
            RadioButton(selected = current == option, enabled = enabled, onClick = { onPick(option) })
            Text(option ?: "default", style = MaterialTheme.typography.bodySmall)
        }
    }
}

@Composable
private fun Privacy(
    defaults: PrivacyDefaults,
    projects: List<AgentProject>,
    busy: Boolean,
    act: (String?, (AgentsAdmin) -> Unit) -> Unit,
) {
    Heading("Privacy: hub defaults")
    Small("Profile ${defaults.profile}, internet ${defaults.internet}, paid models ${if (defaults.allowPaid) "allowed" else "not allowed"}")
    Row(verticalAlignment = Alignment.CenterVertically) {
        PROFILES.forEach {
            RadioButton(selected = defaults.profile == it, enabled = !busy, onClick = { act(null) { a -> a.setDefaults(profile = it) } })
            Text(it, style = MaterialTheme.typography.bodySmall)
        }
    }
    Row(verticalAlignment = Alignment.CenterVertically) {
        INTERNETS.forEach {
            RadioButton(selected = defaults.internet == it, enabled = !busy, onClick = { act(null) { a -> a.setDefaults(internet = it) } })
            Text(it, style = MaterialTheme.typography.bodySmall)
        }
    }
    Toggle("Paid models allowed", "", defaults.allowPaid, !busy) { on -> act(null) { it.setDefaults(allowPaid = on) } }

    Heading("Projects")
    if (projects.isEmpty()) Small("No projects yet. A project is made on the desktop, where its folder is named.")
    projects.forEach { p ->
        Text(p.id, style = MaterialTheme.typography.labelLarge)
        Small("${p.dataClass} data. In effect: ${p.effectiveProfile}, internet ${p.effectiveInternet}, paid ${if (p.effectiveAllowPaid) "yes" else "no"}")
        Choice("Profile", PROFILES, p.profile, !busy) { v -> act(null) { it.setProject(p.id, "profile", v) } }
        Choice("Internet", INTERNETS, p.internet, !busy) { v -> act(null) { it.setProject(p.id, "internet", v) } }
        Row(verticalAlignment = Alignment.CenterVertically) {
            Small("Paid models")
            listOf<Boolean?>(null, false, true).forEach { v ->
                RadioButton(selected = p.allowPaid == v, enabled = !busy, onClick = { act(null) { it.setProject(p.id, "allow_paid", v) } })
                Text(when (v) { null -> "default"; true -> "allow"; false -> "refuse" }, style = MaterialTheme.typography.bodySmall)
            }
        }
    }
}

@Composable
private fun Dollars(label: String, current: Double?, busy: Boolean, onSave: (Double?) -> Unit) {
    var text by remember(current) { mutableStateOf(current?.toString() ?: "") }
    val parsed = text.trim().toDoubleOrNull()
    val valid = text.isBlank() || (parsed != null && parsed >= 0)
    Row(verticalAlignment = Alignment.CenterVertically) {
        OutlinedTextField(
            value = text,
            onValueChange = { text = it },
            label = { Text(label) },
            singleLine = true,
            isError = !valid,
            modifier = Modifier.weight(1f),
        )
        TextButton(enabled = !busy && valid && parsed != current, onClick = { onSave(parsed) }) {
            Text(if (text.isBlank()) "Remove cap" else "Save")
        }
    }
}

@Composable
private fun Spend(
    limits: SpendLimits,
    prices: List<ModelPrice>,
    usage: Pair<SpendTotals, Map<String, SpendTotals>>,
    busy: Boolean,
    act: (String?, (AgentsAdmin) -> Unit) -> Unit,
) {
    Heading("Spend")
    Toggle("Record usage", "", limits.recordUsage, !busy) { on -> act(null) { it.setLimit("record_usage", on) } }
    Toggle("Enforce the caps", "At a cap the hub refuses new calls until the next UTC day.", limits.limitsEnabled, !busy) { on ->
        act(null) { it.setLimit("limits_enabled", on) }
    }
    Toggle("Refuse a paid model with no price", "", limits.refuseUnpriced, !busy) { on ->
        act(null) { it.setLimit("refuse_unpriced", on) }
    }
    Dollars("All together, dollars per day (empty: no cap)", limits.perDay, busy) { v ->
        act("Saved the cap.") { it.setCap(AgentsAdmin.CapScope.ALL, null, v) }
    }
    limits.providers.forEach { (name, cap) ->
        Dollars("Provider $name", cap, busy) { v -> act("Saved the cap.") { it.setCap(AgentsAdmin.CapScope.PROVIDER, name, v) } }
    }
    limits.projects.forEach { (name, cap) ->
        Dollars("Project $name", cap, busy) { v -> act("Saved the cap.") { it.setCap(AgentsAdmin.CapScope.PROJECT, name, v) } }
    }
    NewCap(busy, act)

    Heading("Prices (dollars per million tokens)")
    if (prices.isEmpty()) Small("No prices set.")
    prices.forEach { p ->
        Row(verticalAlignment = Alignment.CenterVertically) {
            Small("${p.key}: in ${p.input}, out ${p.output}" + (p.reasoning?.let { ", reasoning $it" } ?: ""))
            TextButton(enabled = !busy, onClick = { act("Removed ${p.key}.") { it.removePrice(p.key) } }) { Text("Remove") }
        }
    }
    NewPrice(busy, act)

    Heading("Usage")
    val (all, byProvider) = usage
    Small("${all.calls} calls, ${all.tokens} tokens, \$${"%.4f".format(all.costUsd)}" +
        if (all.unknownCostCalls > 0) " (${all.unknownCostCalls} with unknown cost)" else "")
    byProvider.forEach { (name, t) -> Small("$name: ${t.calls} calls, \$${"%.4f".format(t.costUsd)}") }
}

@Composable
private fun NewCap(busy: Boolean, act: (String?, (AgentsAdmin) -> Unit) -> Unit) {
    var name by remember { mutableStateOf("") }
    var dollars by remember { mutableStateOf("") }
    var project by remember { mutableStateOf(false) }
    Small("Add a cap for a provider or a project")
    OutlinedTextField(value = name, onValueChange = { name = it }, label = { Text("Name") }, singleLine = true, modifier = Modifier.fillMaxWidth())
    OutlinedTextField(value = dollars, onValueChange = { dollars = it }, label = { Text("Dollars per day") }, singleLine = true, modifier = Modifier.fillMaxWidth())
    Row(verticalAlignment = Alignment.CenterVertically) {
        RadioButton(selected = !project, onClick = { project = false })
        Text("provider", style = MaterialTheme.typography.bodySmall)
        RadioButton(selected = project, onClick = { project = true })
        Text("project", style = MaterialTheme.typography.bodySmall)
        val amount = dollars.trim().toDoubleOrNull()
        TextButton(enabled = !busy && name.isNotBlank() && amount != null && amount >= 0, onClick = {
            val scope = if (project) AgentsAdmin.CapScope.PROJECT else AgentsAdmin.CapScope.PROVIDER
            act("Saved the cap.") { it.setCap(scope, name.trim(), amount) }
            name = ""
            dollars = ""
        }) { Text("Add") }
    }
}

@Composable
private fun NewPrice(busy: Boolean, act: (String?, (AgentsAdmin) -> Unit) -> Unit) {
    var key by remember { mutableStateOf("") }
    var input by remember { mutableStateOf("") }
    var output by remember { mutableStateOf("") }
    Small("Set a price: provider/model, or a bare model name")
    OutlinedTextField(value = key, onValueChange = { key = it }, label = { Text("provider/model") }, singleLine = true, modifier = Modifier.fillMaxWidth())
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        OutlinedTextField(value = input, onValueChange = { input = it }, label = { Text("Input") }, singleLine = true, modifier = Modifier.weight(1f))
        OutlinedTextField(value = output, onValueChange = { output = it }, label = { Text("Output") }, singleLine = true, modifier = Modifier.weight(1f))
    }
    val i = input.trim().toDoubleOrNull()
    val o = output.trim().toDoubleOrNull()
    TextButton(enabled = !busy && key.isNotBlank() && i != null && o != null && i >= 0 && o >= 0, onClick = {
        act("Saved the price.") { it.setPrice(key.trim(), i!!, o!!) }
        key = ""
        input = ""
        output = ""
    }) { Text("Save price") }
}

@Composable
private fun Tasks(status: AgentsStatus, tasks: List<AgentTask>, busy: Boolean, act: (String?, (AgentsAdmin) -> Unit) -> Unit) {
    Heading("Tasks")
    Row(verticalAlignment = Alignment.CenterVertically) {
        if (status.paused) {
            TextButton(enabled = !busy, onClick = { act("Queue resumed.") { it.resumeQueue() } }) { Text("Resume the queue") }
        } else {
            TextButton(enabled = !busy, onClick = { act("Queue paused.") { it.pauseQueue() } }) { Text("Pause the queue") }
        }
    }
    if (tasks.isEmpty()) Small("No tasks.")
    tasks.forEach { t ->
        Text("${t.id}: ${t.state}", style = MaterialTheme.typography.labelLarge)
        Small("${t.project}, attempt ${t.attempts} of ${t.maxAttempts}" + (t.lane?.let { ", lane $it" } ?: "") + (t.reason?.let { ". $it" } ?: ""))
        if (t.brief.isNotEmpty()) Small(t.brief)
        Row {
            if (t.canApprove) TextButton(enabled = !busy, onClick = { act("Approved ${t.id}.") { it.approve(t.id) } }) { Text("Approve") }
            if (t.canRetry) TextButton(enabled = !busy, onClick = { act("Queued ${t.id} again.") { it.retry(t.id) } }) { Text("Retry") }
            if (t.canCancel) TextButton(enabled = !busy, onClick = { act("Cancelled ${t.id}.") { it.cancel(t.id) } }) { Text("Cancel") }
        }
    }
}
