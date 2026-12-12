package com.modelmistress.core.tools

/**
 * How much the model may use tools, set by the owner.
 *
 * - [OFF]: no tool is offered; the chat is plain.
 * - [ON]: reading tools (the clock, the calculator, files to read and search, the device status) run at once. A change to a
 *   file asks the owner first. A hub action, such as a change to an ARTEX task, asks too.
 * - [FULL_AUTO]: reading and hub actions run at once. File changes run at once only when [FileWrites] is full auto too.
 *   Running a program and opening the network stay off.
 */
enum class ToolUse { OFF, ON, FULL_AUTO }

/**
 * Whether the model may change files in the sandbox, set by the owner.
 *
 * - [OFF]: no file is written or edited, and the write tools are not offered.
 * - [ON]: each write or edit asks the owner first.
 * - [FULL_AUTO]: writes and edits run at once, but only while [ToolUse] is [ToolUse.FULL_AUTO]. Under [ToolUse.ON] they still ask.
 */
enum class FileWrites { OFF, ON, FULL_AUTO }

/**
 * Whether the model may use the phone itself: run programs, open and install apps, read the screen, use the web. Off: none of
 * those tools are offered. Ask: each call asks the owner first. Full auto: the calls run at once, but only while [ToolUse] is
 * full auto too. Under [ToolUse.ON] they still ask.
 */
enum class DeviceControl { OFF, ASK, FULL_AUTO }

/** Turns the two owner settings into the policy the tool loop applies to each class of tool. */
object ToolModes {
    /** The policy for every class of tool under these two settings. Exec and network stay off. Hub follows tool use. */
    fun policies(toolUse: ToolUse, fileWrites: FileWrites, deviceControl: DeviceControl = DeviceControl.OFF): ToolPolicies = ToolPolicies(
        mapOf(
            ToolClass.READ to if (toolUse == ToolUse.OFF) ToolPolicy.DENY else ToolPolicy.AUTO,
            ToolClass.WRITE to writePolicy(toolUse, fileWrites),
            ToolClass.EXEC to devicePolicy(toolUse, deviceControl),
            ToolClass.NET to devicePolicy(toolUse, deviceControl),
            ToolClass.HUB to when (toolUse) {
                ToolUse.OFF -> ToolPolicy.DENY
                ToolUse.ON -> ToolPolicy.ASK
                ToolUse.FULL_AUTO -> ToolPolicy.AUTO
            },
        ),
    )

    /** How a program, app, screen or web call is handled. Off stays off; the owner sets Ask or Full auto. */
    fun devicePolicy(toolUse: ToolUse, deviceControl: DeviceControl): ToolPolicy = when {
        toolUse == ToolUse.OFF || deviceControl == DeviceControl.OFF -> ToolPolicy.DENY
        toolUse == ToolUse.FULL_AUTO && deviceControl == DeviceControl.FULL_AUTO -> ToolPolicy.AUTO
        else -> ToolPolicy.ASK
    }

    /** How a file change is handled: refused, asked for, or run. The stricter of the two settings wins. */
    fun writePolicy(toolUse: ToolUse, fileWrites: FileWrites): ToolPolicy = when {
        toolUse == ToolUse.OFF || fileWrites == FileWrites.OFF -> ToolPolicy.DENY
        toolUse == ToolUse.ON || fileWrites == FileWrites.ON -> ToolPolicy.ASK
        else -> ToolPolicy.AUTO
    }

    /** True when the write and edit tools are offered at all. They are left out of the list the model sees otherwise. */
    fun writesOffered(toolUse: ToolUse, fileWrites: FileWrites): Boolean =
        writePolicy(toolUse, fileWrites) != ToolPolicy.DENY
}
