package com.modelmistress.runtime

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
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
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.util.Locale

/** Lists the models on this device, imports GGUF and LiteRT-LM files, sets the default and deletes. */
@Composable
fun ModelsPanel(
    runtime: ModelRuntime,
    onExportTraining: ((File) -> Unit)? = null,
    showFold: Boolean = false,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var models by remember { mutableStateOf<List<LocalModel>>(emptyList()) }
    var busy by remember { mutableStateOf(false) }
    var message by remember { mutableStateOf<String?>(null) }
    var defaultId by remember { mutableStateOf(runtime.settings.defaultModelId) }
    var linkedNote by remember { mutableStateOf<String?>(null) }
    var folders by remember { mutableStateOf(runtime.settings.modelFolders) }

    fun refresh() {
        scope.launch {
            models = withContext(Dispatchers.IO) { runtime.library.list() }
            linkedNote = runtime.linkedModels.lastError ?: runtime.settings.modelFolders.takeIf { it.isNotEmpty() }?.let { "${models.count { m -> m.linked != null }} model(s) read in place from the allowed folders." }
        }
    }

    val folderPicker = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocumentTree()) { uri ->
        if (uri != null) {
            // A read grant that survives a restart. The app never asks to write: the files stay the owner's.
            runCatching {
                context.contentResolver.takePersistableUriPermission(uri, android.content.Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            runtime.settings.modelFolders = runtime.settings.modelFolders + uri.toString()
            folders = runtime.settings.modelFolders
            message = "Model folder added. Models in it are read in place, not copied."
            refresh()
        }
    }

    LaunchedEffect(Unit) { refresh() }

    val picker = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) {
            scope.launch {
                busy = true
                message = null
                message = try {
                    val imported = withContext(Dispatchers.IO) {
                        runtime.library.import(context.contentResolver, uri)
                    }
                    "Imported ${imported.id}."
                } catch (error: Exception) {
                    error.message ?: "The model could not be imported."
                }
                busy = false
                refresh()
            }
        }
    }

    Column(modifier = modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Button(onClick = { picker.launch(arrayOf("*/*")) }, enabled = !busy) {
                Text("Import model")
            }
            Button(onClick = { folderPicker.launch(null) }, enabled = !busy) {
                Text("Add model folder")
            }
            if (busy) CircularProgressIndicator()
        }
        folders.forEach { tree ->
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    "Folder: ${runtime.linkedModels.label(tree)}",
                    style = MaterialTheme.typography.bodySmall,
                    modifier = Modifier.weight(1f),
                )
                TextButton(onClick = {
                    runCatching {
                        context.contentResolver.releasePersistableUriPermission(
                            android.net.Uri.parse(tree),
                            android.content.Intent.FLAG_GRANT_READ_URI_PERMISSION,
                        )
                    }
                    runtime.settings.modelFolders = runtime.settings.modelFolders - tree
                    folders = runtime.settings.modelFolders
                    refresh()
                }) { Text("Remove folder") }
            }
        }
        ExpertSettings(runtime.settings)
        message?.let { Text(it, style = MaterialTheme.typography.bodySmall) }
        linkedNote?.let { Text(it, style = MaterialTheme.typography.bodySmall) }

        if (models.isEmpty()) {
            Text(
                "No models yet. Import a GGUF or .litertlm file, or add a folder that holds them (for example AI-Models).",
                style = MaterialTheme.typography.bodyMedium,
            )
        }
        models.forEach { model ->
            Column {
                val isDefault = model.id == defaultId
                Text(
                    if (isDefault) "${model.id} (default)" else model.id,
                    style = MaterialTheme.typography.labelLarge,
                )
                Text(
                    "${model.summary} · ${formatSize(model.sizeBytes)}" +
                        (model.linked?.let { " · in folder ${it.folder}, read in place" } ?: "") +
                        (model.info?.contextLength?.let { " · context $it" } ?: ""),
                    style = MaterialTheme.typography.bodySmall,
                )
                memoryWarning(context, model.sizeBytes)?.let { warning ->
                    Text(warning, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.tertiary)
                }
                model.check?.problem?.let { problem ->
                    Text(problem, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
                }
                Row {
                    TextButton(onClick = {
                        runtime.settings.defaultModelId = model.id
                        defaultId = model.id
                    }) { Text("Use by default") }
                    if (model.linked == null) {
                        TextButton(onClick = {
                            runtime.library.delete(model.id)
                            refresh()
                        }) { Text("Delete") }
                    }
                }
            }
        }
        HorizontalDivider()
        HuggingFacePanel(runtime, onInstalled = { refresh() })
        HorizontalDivider()
        ImageModelsPanel(runtime)
        HorizontalDivider()
        BenchmarkPanel(runtime)
        HorizontalDivider()
        MistyPanel(runtime, onExportTraining, showFold)
        HorizontalDivider()
        DesktopsPanel(runtime)
    }
}

/** The warning for a model file bigger than the memory free right now, or null. */
private fun memoryWarning(context: android.content.Context, sizeBytes: Long): String? {
    val manager = context.getSystemService(android.content.Context.ACTIVITY_SERVICE) as? android.app.ActivityManager ?: return null
    val info = android.app.ActivityManager.MemoryInfo()
    manager.getMemoryInfo(info)
    return com.modelmistress.core.models.MemoryFit.warning(sizeBytes, info.availMem, info.totalMem)
}

internal fun formatSize(bytes: Long): String = when {
    bytes >= (1L shl 30) -> String.format(Locale.US, "%.1f GB", bytes / (1L shl 30).toDouble())
    bytes >= (1L shl 20) -> String.format(Locale.US, "%.0f MB", bytes / (1L shl 20).toDouble())
    else -> "$bytes B"
}
