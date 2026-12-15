package com.modelmistress.core.models

import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class MemoryFitTest {
    @Test
    fun fileLargerThanFreeMemoryWarns() {
        val text = MemoryFit.warning(10_800_000_000L, 3_000_000_000L, 8_000_000_000L)!!
        assertTrue(text, "10.8 GB" in text && "3.0 GB" in text && "8.0 GB" in text)
    }

    @Test
    fun fileThatFitsOrUnknownMemoryGivesNoWarning() {
        assertNull(MemoryFit.warning(2_000_000_000L, 3_000_000_000L, 8_000_000_000L))
        assertNull(MemoryFit.warning(10_000_000_000L, 0L, 0L))
        assertNull(MemoryFit.warning(0L, 3_000_000_000L, 8_000_000_000L))
    }
}
