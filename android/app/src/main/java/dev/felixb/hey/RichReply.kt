package dev.felixb.hey

import android.annotation.SuppressLint
import android.graphics.Bitmap
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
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
private val assetPath = Regex("/rich/(?:index\\.html|renderer\\.(?:js|css)|fonts/[A-Za-z0-9_-]+\\.(?:woff2?|ttf))")
private fun Color.css() = String.format(Locale.ROOT, "#%06x", toArgb() and 0xffffff)

@SuppressLint("SetJavaScriptEnabled") // Only bundled scripts run; model output is JSON data, not code.
@Composable
internal fun RichReply(body: String, onFailure: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    val dark = androidx.compose.foundation.isSystemInDarkTheme()
    key(body, colors.onSurface, colors.surfaceContainerLow, dark) {
        var height by remember { mutableFloatStateOf(72f) }
        val invocation = "window.renderReply(${JsonPrimitive(body)}, $dark, " +
            "${JsonPrimitive(colors.onSurface.css())}, ${JsonPrimitive(colors.surfaceContainerLow.css())})"
        AndroidView(modifier = Modifier.fillMaxWidth().height(height.dp), factory = { context ->
            WebView(context).apply {
                setBackgroundColor(android.graphics.Color.TRANSPARENT)
                settings.javaScriptEnabled = true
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
                        if (url != PAGE) view.stopLoading()
                    }

                    override fun onPageFinished(view: WebView, url: String) {
                        if (url != PAGE) return
                        view.evaluateJavascript(invocation, null)
                        fun measure(remaining: Int) {
                            view.postDelayed({
                                if (!view.isAttachedToWindow) return@postDelayed
                                view.evaluateJavascript("window.replyHeight ? [window.replyHeight(),document.documentElement.dataset.rendered==='true'] : null") { result ->
                                    val values = (runCatching { parseLine(result) }.getOrNull()).array()
                                    val measured = values.getOrNull(0).text()?.toFloatOrNull()
                                    if (measured != null && measured > 0) height = measured.coerceIn(1f, 6000f)
                                    if (values.getOrNull(1).text() != "true") {
                                        if (remaining > 0) measure(remaining - 1) else onFailure()
                                    }
                                }
                            }, 100)
                        }
                        measure(50)
                    }
                }
                loadUrl(PAGE)
            }
        }, onRelease = { it.stopLoading(); it.destroy() })
    }
}
