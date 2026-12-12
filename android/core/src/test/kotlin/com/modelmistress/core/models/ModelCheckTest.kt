package com.modelmistress.core.models

import com.modelmistress.core.gguf.GgufReader
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ModelCheckTest {
    private class Gguf {
        val out = ByteArrayOutputStream()
        fun u32(v: Int) = out.write(ByteBuffer.allocate(4).order(ByteOrder.LITTLE_ENDIAN).putInt(v).array())
        fun u64(v: Long) = out.write(ByteBuffer.allocate(8).order(ByteOrder.LITTLE_ENDIAN).putLong(v).array())
        fun str(s: String) { u64(s.length.toLong()); out.write(s.toByteArray()) }
    }

    private fun file(arch: String, blocks: Int, nextn: Int?, tensors: List<Pair<String, Int>>): ByteArray {
        val g = Gguf()
        g.out.write("GGUF".toByteArray()); g.u32(3); g.u64(tensors.size.toLong())
        val keys = mutableListOf<() -> Unit>()
        keys += { g.str("general.architecture"); g.u32(8); g.str(arch) }
        keys += { g.str("$arch.block_count"); g.u32(4); g.u32(blocks) }
        if (nextn != null) keys += { g.str("$arch.nextn_predict_layers"); g.u32(4); g.u32(nextn) }
        g.u64(keys.size.toLong()); keys.forEach { it() }
        tensors.forEach { (n, t) -> g.str(n); g.u32(1); g.u64(8); g.u32(t); g.u64(0) }
        return g.out.toByteArray()
    }

    private fun check(bytes: ByteArray) = ModelCheck.of(GgufReader.scan(bytes.inputStream()))

    @Test
    fun theTensorTableIsRead() {
        val scan = GgufReader.scan(file("llama", 2, null, listOf("token_embd.weight" to 8, "blk.0.attn_q.weight" to 12)).inputStream())
        assertEquals(listOf("token_embd.weight", "blk.0.attn_q.weight"), scan.tensors.map { it.name })
        assertEquals(listOf(8, 12), scan.tensors.map { it.type })
    }

    @Test
    fun anOrdinaryModelIsUsable() {
        val c = check(file("qwen3", 28, null, listOf("token_embd.weight" to 41, "blk.0.attn_q.weight" to 41)))
        assertNull(c.problem)
    }

    @Test
    fun aPrivateTensorTypeIsNamedInTheReason() {
        val c = check(file("qwen4exp", 41, 1, listOf("token_embd.weight" to 8, "blk.1.ffn_gate_exps.weight" to 45)))
        assertTrue(c.problem!!.contains("type 45 (vq3_64)"))
        assertTrue(c.problem!!.contains("Rigel"))
    }

    @Test
    fun aDrafterThatHoldsOnlyTheLastBlockIsNotAChatModel() {
        val c = check(file("qwen4exp", 41, 1, listOf("token_embd.weight" to 8, "blk.40.attn_output.weight" to 8, "blk.40.nextn.eh_proj.weight" to 8)))
        assertTrue(c.problem!!.contains("drafter"))
    }
}
