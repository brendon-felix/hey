package dev.felixb.hey

// Keep only portable markup and size, never a WebView, bitmap or Context.
internal data class RichReplyKey(val body: String, val foreground: String, val panel: String,
    val dark: Boolean, val widthDp: Float, val fontScale: Float)

internal data class RenderedReply(val html: String, val heightDp: Float)

internal class RichReplyCache(private val budget: Int = 2 * 1024 * 1024, private val maxEntries: Int = 32) {
    private val entries = LinkedHashMap<RichReplyKey, RenderedReply>(16, .75f, true)
    private var bytes = 0

    operator fun get(key: RichReplyKey): RenderedReply? = entries[key]

    fun put(key: RichReplyKey, reply: RenderedReply) {
        val cost = cost(key, reply)
        if (cost > budget) return
        entries.remove(key)?.let { bytes -= cost(key, it) }
        entries[key] = reply
        bytes += cost
        while (bytes > budget || entries.size > maxEntries) {
            val oldest = entries.entries.iterator()
            val entry = oldest.next()
            bytes -= cost(entry.key, entry.value)
            oldest.remove()
        }
    }

    fun clear() { entries.clear(); bytes = 0 }

    private fun cost(key: RichReplyKey, reply: RenderedReply) = 2 * (key.body.length + reply.html.length) + 256
}

// Accessed only from the Android main thread.
internal val richReplyCache = RichReplyCache()
