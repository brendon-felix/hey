package dev.felixb.hey

import org.junit.Assert.*
import org.junit.Test

class RichReplyCacheTest {
    private val first = RichReplyKey("diagram", "#fff", "#000", true, 360f, 1f)
    private val result = RenderedReply("<figure>diagram</figure>", 255f)

    @Test fun remembersLayoutAndSeparatesWidthThemeAndFontScale() {
        val cache = RichReplyCache()
        cache.put(first, result)
        assertEquals(result, cache[first])
        assertNull(cache[first.copy(widthDp = 720f)])
        assertNull(cache[first.copy(fontScale = 1.2f)])
        assertNull(cache[first.copy(dark = false)])
    }

    @Test fun evictsLeastRecentAndDoesNotKeepOversizeResults() {
        val cache = RichReplyCache(budget = 800, maxEntries = 2)
        val second = first.copy(body = "second")
        val third = first.copy(body = "third")
        cache.put(first, result)
        cache.put(second, result)
        assertNotNull(cache[first])
        cache.put(third, result)
        assertNotNull(cache[first])
        assertNull(cache[second])
        cache.put(second, RenderedReply("x".repeat(500), 50f))
        assertNull(cache[second])
        cache.clear()
        assertNull(cache[first])
        assertNull(cache[third])
    }
}
