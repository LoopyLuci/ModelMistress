package com.modelmistress.runtime

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import com.modelmistress.engine.PagedExperts

private val BUDGETS = listOf(0 to "Auto", 1024 to "1 GB", 2048 to "2 GB", 4096 to "4 GB")

/** The switches for mixture-of-experts GGUF models. A change applies at the next reply. */
@Composable
fun ExpertSettings(settings: RuntimeSettings) {
    var paged by remember { mutableStateOf(settings.pagedExperts) }
    var budget by remember { mutableStateOf(settings.expertBudgetMiB) }
    var repack by remember { mutableStateOf(settings.repackExperts) }

    Column(modifier = Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text("Mixture-of-experts models", style = MaterialTheme.typography.titleSmall)
        Text(
            "Paged experts keeps only part of a large model in memory and reads the rest from storage as needed.",
            style = MaterialTheme.typography.bodySmall,
        )
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            PagedExperts.values().forEach { choice ->
                FilterChip(
                    selected = paged == choice,
                    onClick = {
                        settings.pagedExperts = choice
                        paged = choice
                    },
                    label = { Text(choice.name.lowercase().replaceFirstChar { it.uppercase() }) },
                )
            }
        }
        if (paged != PagedExperts.OFF) {
            Text("Memory for paged experts", style = MaterialTheme.typography.bodySmall)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                BUDGETS.forEach { (mib, label) ->
                    FilterChip(
                        selected = budget == mib,
                        onClick = {
                            settings.expertBudgetMiB = mib
                            budget = mib
                        },
                        label = { Text(label) },
                    )
                }
            }
        }
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Switch(
                checked = repack,
                onCheckedChange = {
                    settings.repackExperts = it
                    repack = it
                },
            )
            Text(
                "Repack weights (copies every expert into memory; off is usually faster for these models)",
                style = MaterialTheme.typography.bodySmall,
                modifier = Modifier.weight(1f),
            )
        }
    }
}
