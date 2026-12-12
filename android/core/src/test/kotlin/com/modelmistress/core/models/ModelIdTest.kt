package com.modelmistress.core.models

import org.junit.Test
import org.junit.Assert.assertEquals

class ModelIdTest {
    @Test
    fun theIdIsTheNameWithoutItsExtension() {
        assertEquals("Qwen4-35B-A3B-Q8_0", ModelFormat.idOf("Qwen4-35B-A3B-Q8_0.gguf"))
        assertEquals("gemma", ModelFormat.idOf("gemma.litertlm"))
    }

    @Test
    fun oddCharactersBecomeDashes() {
        assertEquals("My-model-v2", ModelFormat.idOf("My model (v2).gguf"))
        assertEquals("a-b", ModelFormat.idOf("a/b.gguf"))
    }

    @Test
    fun aLongNameIsCut() {
        assertEquals(64, ModelFormat.idOf("x".repeat(200) + ".gguf").length)
    }
}
