package com.modelmistress.core.models

/**
 * Whether a model file is larger than the memory the phone has free. The engine reads the file through a memory map, so a
 * larger file still loads, but its weights are paged from storage on every token and the reply is slow and the screen can
 * stutter. The warning says so before the owner loads it.
 */
object MemoryFit {
    /** A sentence for the owner, or null when the file fits in the free memory (or the free memory is unknown). */
    fun warning(modelBytes: Long, freeBytes: Long, totalBytes: Long): String? {
        if (modelBytes <= 0L || freeBytes <= 0L || modelBytes <= freeBytes) return null
        val total = if (totalBytes > 0L) " of ${gb(totalBytes)} GB" else ""
        return "This file is ${gb(modelBytes)} GB and about ${gb(freeBytes)} GB of the phone's memory$total is free. " +
            "It still loads, but its weights are read from storage while it answers, so replies are slow."
    }

    private fun gb(bytes: Long): String = String.format(java.util.Locale.US, "%.1f", bytes / 1_000_000_000.0)
}
