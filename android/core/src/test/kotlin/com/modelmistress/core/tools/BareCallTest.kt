package com.modelmistress.core.tools

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class BareCallTest {
    @Test
    fun aCallWhoseOpeningTagWasSwallowedIsStillRead() {
        val reply = "{\"name\": \"calc\", \"arguments\": {\"expression\": \"17 * 23\"}}\n</tool_call>"
        val parsed = ToolProtocol.parse(reply)!!
        assertEquals(ToolCall("calc", mapOf("expression" to "17 * 23")), parsed.call)
        assertEquals("", ToolProtocol.visibleText(reply))
    }

    @Test
    fun aToolCallTagWrapsABareCall() {
        val reply = "Checking. <tool_call>{\"name\":\"fs_read\",\"arguments\":{\"path\":\"a.txt\"}}</tool_call> Done."
        assertEquals("fs_read", ToolProtocol.parse(reply)!!.call.name)
        assertEquals("Checking. Done.", ToolProtocol.visibleText(reply))
    }

    @Test
    fun bracesInsideAStringDoNotEndTheCall() {
        val reply = "{\"name\":\"fs_write\",\"arguments\":{\"path\":\"a.txt\",\"content\":\"x } y\"}}"
        assertEquals("x } y", ToolProtocol.parse(reply)!!.call.arguments["content"])
    }

    @Test
    fun jsonThatIsNotACallIsLeftAlone() {
        assertNull(ToolProtocol.parse("The data is {\"a\": 1}."))
        assertNull(ToolProtocol.parse("{\"name\": \"calc\"}"))
        assertEquals("The data is {\"a\": 1}.", ToolProtocol.visibleText("The data is {\"a\": 1}."))
    }
}
