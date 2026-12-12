package com.modelmistress.runtime

import android.accessibilityservice.AccessibilityService
import android.os.Bundle
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo

/**
 * Reads the screen and presses things for the assistant. It does nothing on its own: the owner turns it on in the phone's
 * Accessibility settings, and the tools that use it are gated by the Device control setting and the owner's approval.
 */
class MmAccessibilityService : AccessibilityService() {
    override fun onServiceConnected() {
        instance = this
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) = Unit

    override fun onInterrupt() = Unit

    override fun onDestroy() {
        if (instance === this) instance = null
        super.onDestroy()
    }

    /** The text of the active window, one line per node that has text, a description or can be pressed. Null when nothing is open. */
    fun dump(): String? {
        val root = rootInActiveWindow ?: return null
        val lines = mutableListOf<String>()
        walk(root, 0, lines)
        return "App: ${root.packageName}\n" + lines.joinToString("\n")
    }

    private fun walk(node: AccessibilityNodeInfo, depth: Int, out: MutableList<String>) {
        if (out.size >= MAX_NODES) return
        val text = node.text?.toString()?.trim().orEmpty()
        val desc = node.contentDescription?.toString()?.trim().orEmpty()
        val label = text.ifEmpty { desc }
        if (node.isVisibleToUser && (label.isNotEmpty() || node.isClickable || node.isEditable)) {
            val flags = buildString {
                if (node.isClickable) append(" [button]")
                if (node.isEditable) append(" [input]")
                if (node.isScrollable) append(" [scrolls]")
            }
            out += "${"  ".repeat(minOf(depth, 6))}${label.take(200)}$flags"
        }
        for (i in 0 until node.childCount) node.getChild(i)?.let { walk(it, depth + 1, out) }
    }

    /** Presses the first visible node whose text or description contains [target]. True when one was pressed. */
    fun click(target: String): Boolean {
        val root = rootInActiveWindow ?: return false
        val nodes = root.findAccessibilityNodeInfosByText(target)
        for (node in nodes) {
            var n: AccessibilityNodeInfo? = node
            while (n != null) {
                if (n.isClickable && n.performAction(AccessibilityNodeInfo.ACTION_CLICK)) return true
                n = n.parent
            }
        }
        return false
    }

    /** Types [text] into the focused input, or the first input on screen. */
    fun type(text: String): Boolean {
        val root = rootInActiveWindow ?: return false
        val target = root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT) ?: firstEditable(root) ?: return false
        val args = Bundle().apply { putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text) }
        return target.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)
    }

    fun scroll(forward: Boolean): Boolean {
        val root = rootInActiveWindow ?: return false
        val node = firstScrollable(root) ?: return false
        return node.performAction(
            if (forward) AccessibilityNodeInfo.ACTION_SCROLL_FORWARD else AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD,
        )
    }

    fun back(): Boolean = performGlobalAction(GLOBAL_ACTION_BACK)

    fun home(): Boolean = performGlobalAction(GLOBAL_ACTION_HOME)

    private fun firstEditable(node: AccessibilityNodeInfo): AccessibilityNodeInfo? {
        if (node.isEditable) return node
        for (i in 0 until node.childCount) node.getChild(i)?.let { c -> firstEditable(c)?.let { return it } }
        return null
    }

    private fun firstScrollable(node: AccessibilityNodeInfo): AccessibilityNodeInfo? {
        if (node.isScrollable) return node
        for (i in 0 until node.childCount) node.getChild(i)?.let { c -> firstScrollable(c)?.let { return it } }
        return null
    }

    companion object {
        private const val MAX_NODES = 150

        @Volatile
        var instance: MmAccessibilityService? = null
            private set
    }
}
