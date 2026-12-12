package com.modelmistress.core.web

import java.net.InetAddress
import java.net.URI
import java.net.URLDecoder
import java.net.URLEncoder

/** One search result. */
data class SearchHit(val title: String, val url: String, val snippet: String)

/** A page link: what it says and where it goes, as an absolute http(s) address. */
data class PageLink(val text: String, val url: String)

/**
 * Pure helpers for the model's web tools: turning a page into text and links, reading a search result page, and deciding which
 * addresses a model may fetch. A page is data, never instructions; the tools say so in what they return.
 */
object Web {
    const val SEARCH_ENGINE = "https://html.duckduckgo.com/html/?q="

    fun searchUrl(query: String): String = SEARCH_ENGINE + URLEncoder.encode(query.trim(), "UTF-8")

    /**
     * Refuses an address a model must not fetch: not http or https, one that carries a user name or password, or a name that is
     * the phone itself or a private network. Returns the parsed address. Names are checked again after DNS with [isPublic].
     */
    fun check(url: String): URI {
        val uri = try { URI(url.trim()) } catch (e: Exception) { throw IllegalArgumentException("that is not a valid web address") }
        require(uri.scheme == "http" || uri.scheme == "https") { "only http and https addresses are fetched" }
        require(uri.userInfo == null) { "addresses with a user name or password are not fetched" }
        val host = uri.host?.lowercase() ?: throw IllegalArgumentException("that address has no host")
        require(host != "localhost" && !host.endsWith(".localhost") && !host.endsWith(".local") && !host.endsWith(".internal")) {
            "addresses on this phone or the local network are not fetched"
        }
        return uri
    }

    /** True for an address on the public internet: not loopback, private, link-local, carrier-grade NAT or multicast. */
    fun isPublic(address: InetAddress): Boolean {
        if (address.isAnyLocalAddress || address.isLoopbackAddress || address.isLinkLocalAddress ||
            address.isSiteLocalAddress || address.isMulticastAddress
        ) return false
        val b = address.address
        if (b.size == 4) {
            val a = b[0].toInt() and 0xFF
            val c = b[1].toInt() and 0xFF
            if (a == 100 && c in 64..127) return false // carrier-grade NAT, including Tailscale
            if (a == 0 || a >= 240) return false
        } else if (b.size == 16) {
            if ((b[0].toInt() and 0xFE) == 0xFC) return false // unique local fc00::/7
        }
        return true
    }

    /** The visible text of a page: scripts and styles dropped, tags removed, spaces collapsed. */
    fun readable(html: String): String = html
        .replace(Regex("(?is)<!--.*?-->"), " ")
        .replace(Regex("(?is)<(script|style|noscript|svg|head)[^>]*>.*?</\\1>"), " ")
        .replace(Regex("(?i)</?(p|div|br|li|tr|td|th|h[1-6]|section|article|ul|ol|table|header|footer|nav)[^>]*>"), "\n")
        .replace(Regex("(?s)<[^>]+>"), "")
        .let(::unescape)
        .replace(Regex("[ \\t\\r\\f]+"), " ")
        .replace(Regex("\\s*\\n\\s*"), "\n")
        .replace(Regex("\\n{3,}"), "\n\n")
        .trim()

    fun title(html: String): String =
        Regex("(?is)<title[^>]*>(.*?)</title>").find(html)?.groupValues?.get(1)?.let { unescape(it).trim().replace(Regex("\\s+"), " ") }.orEmpty()

    /** The links of a page, with text, resolved against [base]. Fragments, scripts and mail links are left out; repeats are merged. */
    fun links(html: String, base: String, limit: Int = 25): List<PageLink> {
        val baseUri = runCatching { URI(base) }.getOrNull() ?: return emptyList()
        val seen = LinkedHashMap<String, String>()
        Regex("(?is)<a\\s[^>]*?href\\s*=\\s*([\"'])(.*?)\\1[^>]*>(.*?)</a>").findAll(html).forEach { m ->
            val href = unescape(m.groupValues[2]).trim()
            if (href.isEmpty() || href.startsWith("#") || href.startsWith("javascript:") || href.startsWith("mailto:") || href.startsWith("tel:")) return@forEach
            val abs = runCatching { baseUri.resolve(href).toString() }.getOrNull() ?: return@forEach
            if (!abs.startsWith("http://") && !abs.startsWith("https://")) return@forEach
            val text = readable(m.groupValues[3]).replace('\n', ' ').trim().take(100)
            val key = abs.substringBefore('#')
            if (!seen.containsKey(key) || (seen[key].isNullOrEmpty() && text.isNotEmpty())) seen[key] = text
        }
        return seen.entries.filter { it.value.isNotEmpty() }.take(limit).map { PageLink(it.value, it.key) }
    }

    /** Results from a DuckDuckGo HTML results page, with the real address behind its redirect link. */
    fun searchResults(html: String, limit: Int = 8): List<SearchHit> {
        val hits = mutableListOf<SearchHit>()
        val titles = Regex("(?is)<a[^>]*class=\"[^\"]*result__a[^\"]*\"[^>]*href=\"([^\"]+)\"[^>]*>(.*?)</a>").findAll(html).toList()
        val snippets = Regex("(?is)<a[^>]*class=\"[^\"]*result__snippet[^\"]*\"[^>]*>(.*?)</a>").findAll(html).map { readable(it.groupValues[1]) }.toList()
        titles.forEachIndexed { i, m ->
            val url = realAddress(unescape(m.groupValues[1])) ?: return@forEachIndexed
            if (hits.size < limit) hits += SearchHit(readable(m.groupValues[2]).replace('\n', ' '), url, snippets.getOrElse(i) { "" }.replace('\n', ' '))
        }
        return hits
    }

    private fun realAddress(href: String): String? {
        val full = if (href.startsWith("//")) "https:$href" else href
        val param = Regex("[?&]uddg=([^&]+)").find(full)?.groupValues?.get(1)
        val target = if (param != null) URLDecoder.decode(param, "UTF-8") else full
        return target.takeIf { it.startsWith("http://") || it.startsWith("https://") }
    }

    private fun unescape(text: String): String = text
        .replace("&nbsp;", " ").replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">")
        .replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'")
        .replace(Regex("&#(\\d+);")) { m -> m.groupValues[1].toIntOrNull()?.let { String(Character.toChars(it)) } ?: m.value }
}
