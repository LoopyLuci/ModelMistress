package com.modelmistress.runtime

import android.content.Context
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import com.modelmistress.core.gguf.GgufReader
import com.modelmistress.core.gguf.GgufScan
import com.modelmistress.core.models.ModelFormat

/**
 * The model folders the owner allowed: folders picked with the system folder picker. The app can read only those folders (a
 * persisted read grant), and it loads a model from one in place, without a copy. The files stay the owner's: the app never
 * writes to them or deletes them. Only .gguf files directly inside a folder are listed.
 */
class LinkedModels(private val context: Context, private val folders: () -> List<String>) {
    /** One model file in an allowed folder. */
    data class Entry(val id: String, val uri: Uri, val sizeBytes: Long, val folder: String)

    private val scans = HashMap<String, GgufScan?>()

    /** Why the last listing of a folder failed, or null. Shown on the Models screen. */
    @Volatile
    var lastError: String? = null
        private set

    fun list(): List<Entry> = folders().flatMap { tree ->
        runCatching { entries(Uri.parse(tree)) }
            .onSuccess { lastError = null }
            .onFailure { lastError = "Folder ${label(tree)} could not be read: ${it.javaClass.simpleName} ${it.message}" }
            .getOrDefault(emptyList())
    }
        .distinctBy { it.id }
        .sortedBy { it.id }

    fun find(id: String): Entry? = list().firstOrNull { it.id == id }

    /** The header and tensor table of [entry]. Kept per file so a list refresh does not read the file again. */
    fun scan(entry: Entry): GgufScan? = synchronized(scans) {
        scans.getOrPut(entry.uri.toString() + "#" + entry.sizeBytes) {
            runCatching { context.contentResolver.openInputStream(entry.uri)?.use { GgufReader.scan(it) } }.getOrNull()
        }
    }

    /** Opens the file for the engine. The caller closes it when the model is unloaded. */
    fun open(entry: Entry): ParcelFileDescriptor =
        context.contentResolver.openFileDescriptor(entry.uri, "r") ?: throw java.io.IOException("The model file could not be opened.")

    /** A short name for a folder, for the screen. */
    fun label(tree: String): String =
        runCatching { Uri.decode(DocumentsContract.getTreeDocumentId(Uri.parse(tree))).substringAfter(':').ifEmpty { "Internal storage" } }
            .getOrDefault(tree)

    private fun entries(tree: Uri): List<Entry> {
        val parent = DocumentsContract.getTreeDocumentId(tree)
        val children = DocumentsContract.buildChildDocumentsUriUsingTree(tree, parent)
        val columns = arrayOf(
            DocumentsContract.Document.COLUMN_DOCUMENT_ID,
            DocumentsContract.Document.COLUMN_DISPLAY_NAME,
            DocumentsContract.Document.COLUMN_SIZE,
        )
        val out = mutableListOf<Entry>()
        context.contentResolver.query(children, columns, null, null, null)?.use { cursor ->
            while (cursor.moveToNext()) {
                val name = cursor.getString(1) ?: continue
                if (ModelFormat.of(name) != ModelFormat.GGUF) continue
                val id = ModelFormat.idOf(name)
                if (id.isEmpty()) continue
                out += Entry(id, DocumentsContract.buildDocumentUriUsingTree(tree, cursor.getString(0)), cursor.getLong(2), label(tree.toString()))
            }
        }
        return out
    }
}
