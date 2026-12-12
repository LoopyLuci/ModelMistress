package com.modelmistress.core.web

import java.net.InetAddress
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class WebTest {
    @Test
    fun readableDropsScriptsAndTagsAndKeepsParagraphs() {
        val html = "<html><head><title>T</title><style>a{}</style></head><body><script>x()</script><h1>Hello &amp; welcome</h1><p>One</p><p>Two</p></body></html>"
        assertEquals("Hello & welcome\nOne\nTwo", Web.readable(html))
        assertEquals("T", Web.title(html))
    }

    @Test
    fun linksAreResolvedAndFilteredAndMerged() {
        val html = "<a href=\"/a\">Alpha</a><a href=\"#top\">Top</a><a href=\"javascript:x()\">JS</a><a href=\"mailto:a@b.c\">Mail</a>" +
            "<a href=\"https://other.example/x?y=1&amp;z=2\"><b>Other</b> site</a><a href=\"/a\">Alpha again</a>"
        val links = Web.links(html, "https://site.example/dir/page")
        assertEquals(listOf(PageLink("Alpha", "https://site.example/a"), PageLink("Other site", "https://other.example/x?y=1&z=2")), links)
    }

    @Test
    fun searchResultsGiveTheRealAddressBehindTheRedirect() {
        val html = "<div><a rel=\"nofollow\" class=\"result__a\" href=\"//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.org%2Fpage%3Fa%3D1&amp;rut=abc\">Example <b>page</b></a>" +
            "<a class=\"result__snippet\" href=\"x\">A short <b>snippet</b>.</a></div>"
        val hits = Web.searchResults(html)
        assertEquals(1, hits.size)
        assertEquals("Example page", hits[0].title)
        assertEquals("https://example.org/page?a=1", hits[0].url)
        assertEquals("A short snippet.", hits[0].snippet)
        assertEquals("https://html.duckduckgo.com/html/?q=cats+and+dogs", Web.searchUrl("cats and dogs"))
    }

    @Test
    fun theGuardRefusesOddSchemesLoginsAndLocalNames() {
        Web.check("https://example.org/x")
        for (bad in listOf("file:///etc/passwd", "ftp://example.org", "https://user:pw@example.org", "http://localhost:8080", "http://printer.local/", "notaurl")) {
            val refused = runCatching { Web.check(bad) }.isFailure
            assertTrue(bad, refused)
        }
    }

    @Test
    fun onlyPublicAddressesAreAllowed() {
        fun ip(s: String) = InetAddress.getByName(s)
        for (private in listOf("127.0.0.1", "10.1.2.3", "192.168.1.5", "172.16.0.9", "169.254.1.1", "100.69.125.51", "0.0.0.0", "::1", "fd00::1")) {
            assertFalse(private, Web.isPublic(ip(private)))
        }
        assertTrue(Web.isPublic(ip("93.184.216.34")))
        assertTrue(Web.isPublic(ip("2606:2800:220:1:248:1893:25c8:1946")))
    }
}
