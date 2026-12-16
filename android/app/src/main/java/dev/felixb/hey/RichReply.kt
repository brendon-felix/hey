package dev.felixb.hey

import android.annotation.SuppressLint
import android.graphics.Bitmap
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.unit.dp
import kotlinx.serialization.json.JsonPrimitive
import java.io.ByteArrayInputStream
import java.io.IOException
import java.util.Locale

private val richSyntax = Regex("(?im)^ {0,3}(?:`{3,}|~{3,})[ \\t]*(?:mermaid|math)\\b|\\\\[\\[(]|(?<![\\\\$])\\$(?=\\S)[^$\\r\\n]+?\\$(?![0-9])|\\$\\$")
internal fun hasRichReply(body: String): Boolean = body.length <= 60_000 && richSyntax.containsMatchIn(body)

private const val HOST = "hey-renderer.invalid"
private const val PAGE = "https://$HOST/rich/index.html"
private const val CACHED_PAGE = "https://$HOST/rich/cached.html"

private fun cachedDocument(key: RichReplyKey, reply: RenderedReply) = """
    <!doctype html><html lang="en"><head><meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    <meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'self' 'unsafe-inline'; font-src 'self'; base-uri 'none'; form-action 'none'">
    <link rel="stylesheet" href="renderer.css"></head>
    <body style="color:${key.foreground};--panel:${key.panel};color-scheme:${if (key.dark) "dark" else "light"}">
    <main id="reply">${reply.html}</main></body></html>
""".trimIndent()
private val assetPath = Regex("/rich/(?:index\\.html|renderer\\.(?:js|css)|fonts/[A-Za-z0-9_-]+\\.(?:woff2?|ttf))")
private fun Color.css() = String.format(Locale.ROOT, "#%06x", toArgb() and 0xffffff)

@Composable
internal fun RichReply(body: String, onFailure: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    val dark = androidx.compose.foundation.isSystemInDarkTheme()
    val fontScale = LocalDensity.current.fontScale
    BoxWithConstraints(Modifier.fillMaxWidth()) {
        val cacheKey = remember(body, colors.onSurface, colors.surfaceContainerLow, dark, maxWidth, fontScale) {
            RichReplyKey(body, colors.onSurface.css(), colors.surfaceContainerLow.css(), dark, maxWidth.value, fontScale)
        }
        key(cacheKey) { RichReplyView(cacheKey, onFailure) }
    }
}

@SuppressLint("SetJavaScriptEnabled") // Only bundled scripts run; model output is JSON data, not code.
@Composable
private fun RichReplyView(cacheKey: RichReplyKey, onFailure: () -> Unit) {
        val cached = remember { richReplyCache[cacheKey] }
        var height by remember { mutableFloatStateOf(cached?.heightDp ?: 72f) }
        val (body, foreground, panel, dark) = cacheKey
        val invocation = "window.renderReply(${JsonPrimitive(body)}, $dark, " +
            "${JsonPrimitive(foreground)}, ${JsonPrimitive(panel)})"
        AndroidView(modifier = Modifier.fillMaxWidth().height(height.dp), factory = { context ->
            WebView(context).apply {
                setBackgroundColor(android.graphics.Color.TRANSPARENT)
                settings.javaScriptEnabled = cached == null
                settings.textZoom = (cacheKey.fontScale * 100).toInt().coerceAtLeast(1)
                settings.allowFileAccess = false
                settings.allowContentAccess = false
                settings.domStorageEnabled = false
                settings.javaScriptCanOpenWindowsAutomatically = false
                settings.setSupportMultipleWindows(false)
                importantForAutofill = android.view.View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
                webViewClient = object : WebViewClient() {
                    override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest) = true

                    override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse {
                        val url = request.url
                        val path = url.encodedPath.orEmpty()
                        if (request.method == "GET" && url.scheme == "https" && url.host == HOST &&
                            assetPath.matches(path)) {
                            val mime = when (path.substringAfterLast('.')) {
                                "html" -> "text/html"
                                "js" -> "application/javascript"
                                "css" -> "text/css"
                                "woff2" -> "font/woff2"
                                "woff" -> "font/woff"
                                else -> "font/ttf"
                            }
                            try { return WebResourceResponse(mime, "UTF-8", context.assets.open(path.drop(1))) }
                            catch (_: IOException) { /* Deny missing assets too. */ }
                        }
                        return WebResourceResponse("text/plain", "UTF-8", 403, "Blocked", mapOf(), ByteArrayInputStream(byteArrayOf()))
                    }

                    override fun onPageStarted(view: WebView, url: String, favicon: Bitmap?) {
                        if (url != PAGE && url != CACHED_PAGE) view.stopLoading()
                    }

                    override fun onPageFinished(view: WebView, url: String) {
                        if (url != PAGE) return
                        view.evaluateJavascript(invocation, null)
                        fun measure(remaining: Int) {
                            view.postDelayed({
                                if (!view.isAttachedToWindow) return@postDelayed
                                view.evaluateJavascript("window.replyHeight ? [window.replyHeight(),document.documentElement.dataset.rendered==='true' ? document.querySelector('#reply').innerHTML : null] : null") { result ->
                                    if (!view.isAttachedToWindow) return@evaluateJavascript
                                    val values = (runCatching { parseLine(result) }.getOrNull()).array()
                                    val measured = values.getOrNull(0).text()?.toFloatOrNull()
                                    val html = values.getOrNull(1).text()
                                    if (html != null && measured != null && measured > 0) {
                                        height = measured.coerceIn(1f, 6000f)
                                        richReplyCache.put(cacheKey, RenderedReply(html, height))
                                    } else {
                                        if (remaining > 0) measure(remaining - 1) else onFailure()
                                    }
                                }
                            }, 100)
                        }
                        measure(50)
                    }
                }
                if (cached == null) loadUrl(PAGE)
                else loadDataWithBaseURL(CACHED_PAGE, cachedDocument(cacheKey, cached), "text/html", "UTF-8", null)
            }
        }, onRelease = { it.stopLoading(); it.destroy() })
}
