package dev.felixb.hey

import java.io.IOException
import java.math.BigInteger
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.channels.trySendBlocking
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.flow.firstOrNull
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.single
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import okhttp3.Call
import okhttp3.Callback
import okhttp3.HttpUrl
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody
import okhttp3.Response
import okio.BufferedSink

internal class HttpFailure(val status: Int) : IOException("hey returned HTTP $status.")
internal class ProtocolMismatch : IOException("This server uses a different hey protocol version.")

internal class AccessCredentials(val clientId: String, val clientSecret: String)

internal class Connection private constructor(val url: HttpUrl, val token: String, val access: AccessCredentials?) {
    companion object {
        fun read(host: String, token: String, clientId: String = "", clientSecret: String = ""): Connection? {
            val url = host.trim().toHttpUrlOrNull() ?: return null
            val secret = token.trim()
            if (!url.isHttps || url.username.isNotEmpty() || url.password.isNotEmpty() ||
                url.query != null || url.fragment != null || secret.isEmpty() ||
                secret.any { it !in '!'..'~' }
            ) return null
            val id = clientId.trim()
            val accessSecret = clientSecret.trim()
            val access = when {
                id.isEmpty() && accessSecret.isEmpty() -> null
                id.isEmpty() || accessSecret.isEmpty() || (id + accessSecret).any { it !in '!'..'~' } -> return null
                else -> AccessCredentials(id, accessSecret)
            }
            return Connection(url, secret, access)
        }
    }
}

internal class HeyApi(
    private val url: HttpUrl,
    private val token: String,
    private val http: OkHttpClient = client,
    private val access: AccessCredentials? = null,
) {
    constructor(connection: Connection) : this(connection.url, connection.token, access = connection.access)

    companion object {
        private const val VERSION = "2"
        private const val PROTOCOL = "x-hey-protocol"
        private val client = OkHttpClient.Builder()
            .followRedirects(false)
            .followSslRedirects(false)
            .retryOnConnectionFailure(false)
            .readTimeout(65, TimeUnit.SECONDS) // The host sends a heartbeat every 30s.
            .build()
    }

    private fun request(vararg path: String, after: Long? = null,
        query: Map<String, String> = emptyMap()): Request.Builder {
        val endpoint = url.newBuilder().addPathSegment("v1")
        path.forEach(endpoint::addPathSegment)
        if (after != null) endpoint.addQueryParameter("after", after.toString())
        query.forEach { (key, value) -> endpoint.addQueryParameter(key, value) }
        return Request.Builder().url(endpoint.build()).header(PROTOCOL, VERSION)
            .header("Authorization", "Bearer $token").apply {
                access?.let {
                    header("CF-Access-Client-Id", it.clientId)
                    header("CF-Access-Client-Secret", it.clientSecret)
                }
            }
    }

    suspend fun threads(): List<ThreadSummary> = withContext(Dispatchers.Default) {
        val raw = exchange(request("threads").build(), Body.Json).single()
        (parseLine(raw) as? JsonArray ?: throw WireException()).mapNotNull(ThreadSummary::read)
    }

    fun activity() = lines(request("activity"))
    fun open(thread: String) = lines(request("threads", thread))
    fun openRecent(thread: String) = lines(historyRequest(thread))
    suspend fun olderHistory(thread: String, before: Int): HistoryWindow =
        HistoryWindow.read(lines(historyRequest(thread, before)).firstOrNull() ?: throw WireException(), recent = false)

    private fun historyRequest(thread: String, before: Int? = null): Request.Builder {
        val request = request("threads", thread).build()
        val endpoint = request.url.newBuilder().addQueryParameter("history_limit", HISTORY_PAGE_SIZE.toString())
        if (before != null) endpoint.addQueryParameter("history_before", before.toString())
        return request.newBuilder().url(endpoint.build())
    }
    fun follow(thread: String, run: ULong, after: Long) =
        lines(request("threads", thread, "runs", run.toString(), after = after))

    suspend fun defaults(): JsonObject = parseLine(exchange(request("defaults").build(), Body.Json).single())
        .requiredObject()

    private fun runPayload(prompt: String, defaults: JsonObject,
        attachments: List<ChatAttachment>): JsonObject {
        val model = defaults.text("model")?.takeIf(String::isNotBlank) ?: throw WireException()
        return JsonObject(mapOf(
            "prompt" to JsonPrimitive(prompt),
            "model" to JsonPrimitive(model),
            "thinking" to (defaults["thinking"] ?: JsonNull),
            "attachments" to JsonArray(attachments.map { it.payload }),
        ))
    }

    suspend fun start(thread: String, prompt: String, defaults: JsonObject,
        attachments: List<ChatAttachment> = emptyList()): ULong {
        val payload = runPayload(prompt, defaults, attachments)
        // The host owns the run as soon as it sends Began. Leave this stream
        // and open the thread again so it reconciles with the same snapshot path.
        val write = request("threads", thread, "run").header("x-hey-surface", "android")
        val began = lines(write.post(oneShotJson(payload))).firstOrNull()
        return began?.takeIf { it.text("event") == "began" }?.runId("run") ?: throw WireException()
    }

    suspend fun outbox(thread: String): SharedOutbox = SharedOutbox.read(parseLine(
        exchange(request("threads", thread, "outbox", query = mapOf("claimed" to "true")).build(), Body.Json).single(),
    ).requiredObject())

    suspend fun enqueueReply(thread: String, reply: QueuedReply, defaults: JsonObject) {
        enqueue(thread, JsonObject(mapOf("id" to JsonPrimitive(reply.id), "kind" to JsonPrimitive("follow_up"),
            "request" to runPayload(reply.text, defaults, reply.attachments))))
    }

    suspend fun enqueueSteering(thread: String, run: ULong, reply: QueuedReply) {
        enqueue(thread, JsonObject(mapOf("id" to JsonPrimitive(reply.id), "kind" to JsonPrimitive("steer"),
            "run" to JsonPrimitive(BigInteger(run.toString())), "message" to JsonObject(mapOf(
                "prompt" to JsonPrimitive(reply.text), "attachments" to JsonArray(reply.attachments.map { it.payload }),
            )))))
    }

    private suspend fun enqueue(thread: String, payload: JsonObject) {
        val write = request("threads", thread, "outbox").header("x-hey-surface", "android").post(oneShotJson(payload))
        exchange(write.build(), Body.Empty).single()
    }

    suspend fun removeQueueItem(thread: String, id: String) {
        exchange(request("threads", thread, "outbox", id).delete().build(), Body.Empty).single()
    }

    suspend fun pauseQueue(thread: String, paused: Boolean) {
        val write = request("threads", thread, "outbox", "pause").put(oneShotJson(JsonPrimitive(paused)))
        exchange(write.build(), Body.Empty).single()
    }

    suspend fun goal(thread: String, condition: String?) {
        val write = request("threads", thread, "goal").put(oneShotJson(condition?.let(::JsonPrimitive) ?: JsonNull))
        exchange(write.build(), Body.Empty).single()
    }

    suspend fun compact(thread: String, focus: String) {
        val write = request("threads", thread, "compact").post(oneShotJson(JsonPrimitive(focus)))
        exchange(write.build(), Body.Empty).single()
    }

    suspend fun projects(): List<String> = parseLine(exchange(request("projects").build(), Body.Json).single())
        .requiredObject().keys.sorted()

    suspend fun updateConversation(thread: String, field: String, value: JsonElement) {
        val write = request("threads", thread, field).put(oneShotJson(value))
        exchange(write.build(), Body.Empty).single()
    }

    suspend fun deleteConversation(thread: String) {
        exchange(request("threads", thread).delete().build(), Body.Empty).single()
    }

    /** Tells the host whether this app is in front, and what it shows. Holds for 30 seconds. */
    suspend fun present(client: String, focused: Boolean, thread: String?) {
        val payload = JsonObject(mapOf("client" to JsonPrimitive(client), "focused" to JsonPrimitive(focused),
            "thread" to (thread?.let(::JsonPrimitive) ?: JsonNull)))
        exchange(request("presence").put(oneShotJson(payload)).build(), Body.Empty).single()
    }

    suspend fun registerDevice(id: String) {
        exchange(request("push", "devices").put(devicePayload(id)).build(), Body.Empty).single()
    }

    suspend fun unregisterDevice(id: String) {
        exchange(request("push", "devices").delete(devicePayload(id)).build(), Body.Empty).single()
    }

    private fun devicePayload(id: String) = oneShotJson(JsonObject(mapOf("id" to JsonPrimitive(id))))

    suspend fun stop(thread: String) {
        exchange(request("threads", thread, "run").delete().build(), Body.Empty).single()
    }

    suspend fun steer(thread: String, prompt: String) {
        val payload = JsonObject(mapOf("prompt" to JsonPrimitive(prompt)))
        val write = request("threads", thread, "steer").post(oneShotJson(payload))
        exchange(write.build(), Body.Empty).single()
    }

    suspend fun withdrawSteering(thread: String, prompt: String) {
        val write = request("threads", thread, "steer").delete(oneShotJson(JsonPrimitive(prompt)))
        exchange(write.build(), Body.Empty).single()
    }

    suspend fun setPlanning(thread: String, on: Boolean) {
        val write = request("threads", thread, "plan").put(oneShotJson(JsonPrimitive(on)))
        exchange(write.build(), Body.Empty).single()
    }

    suspend fun answer(thread: String, run: ULong, approval: Long, decision: JsonElement) {
        val request = request("threads", thread, "runs", run.toString(), "approvals", approval.toString())
        exchange(request.post(oneShotJson(decision)).build(), Body.Empty).single()
    }

    private fun oneShotJson(payload: JsonElement): RequestBody = object : RequestBody() {
        private val bytes = payload.toString().encodeToByteArray()
        override fun contentType() = "application/json".toMediaType()
        override fun contentLength() = bytes.size.toLong()
        override fun isOneShot() = true // No automatic HTTP follow-up can repeat a write.
        override fun writeTo(sink: BufferedSink) { sink.write(bytes) }
    }

    private fun lines(builder: Request.Builder) =
        exchange(builder.header("Accept", "application/x-ndjson").build(), Body.Lines)
            // An extra flowOn channel can drop a fully received prefix when a
            // later line breaks the stream. Parse off-main without that channel.
            .map { withContext(Dispatchers.Default) { parseLine(it).requiredObject() } }

    private enum class Body { Lines, Json, Empty }

    private fun exchange(request: Request, body: Body) = callbackFlow {
        val call = http.newCall(request)
        call.enqueue(object : Callback {
            override fun onFailure(call: Call, e: IOException) { close(e) }

            override fun onResponse(call: Call, response: Response) {
                try {
                    response.use {
                        val announced = it.header(PROTOCOL)
                        if (announced != null && announced.trim().toIntOrNull() != VERSION.toInt()) {
                            throw ProtocolMismatch()
                        }
                        if (!it.isSuccessful) throw HttpFailure(it.code)
                        if (body == Body.Empty) {
                            if (it.code != 204) throw WireException()
                            trySendBlocking("")
                        } else {
                            val payload = it.body ?: throw WireException()
                            val expected = if (body == Body.Json) "json" else "x-ndjson"
                            val type = payload.contentType()
                            if (type?.type != "application" || type.subtype != expected) throw WireException()
                            if (body == Body.Json) {
                                trySendBlocking(payload.string())
                            } else {
                                val source = payload.source()
                                while (!source.exhausted()) {
                                    // A partial line at EOF is a broken stream, never an event.
                                    val line = source.readUtf8LineStrict()
                                    if (line.isNotBlank() && trySendBlocking(line).isFailure) break
                                }
                            }
                        }
                    }
                    close()
                } catch (e: IOException) {
                    close(e)
                }
            }
        })
        awaitClose { call.cancel() }
    }
}
