package dev.felixb.hey

import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.Assert.*
import org.junit.Test

class AccessCredentialsTest {
    @Test
    fun credentialsAreOptionalButMustBeACompleteValidPair() {
        val host = "https://hey.example.test"
        assertNull(Connection.read(host, "hey-token")!!.access)
        assertNull(Connection.read(host, "hey-token", "id"))
        assertNull(Connection.read(host, "hey-token", clientSecret = "secret"))
        assertNull(Connection.read(host, "hey-token", "id\r\nheader", "secret"))
        val access = requireNotNull(Connection.read(host, "hey-token", " id ", " secret ")?.access)
        assertEquals("id", access.clientId)
        assertEquals("secret", access.clientSecret)
    }

    @Test
    fun sendsBothAuthenticationLayersOnRequestsAndStreamsWithoutFollowingRedirects() = runBlocking {
        MockWebServer().use { server ->
            val client = HeyApi(server.url("/"), "hey-token", access = AccessCredentials("test-id", "test-secret"))
            server.enqueue(MockResponse().setHeader("Content-Type", "application/json").setBody("{}"))
            client.defaults()
            server.enqueue(MockResponse().setHeader("Content-Type", "application/x-ndjson").setBody("{}\n"))
            client.follow("thread", 42uL, 10).first()
            server.enqueue(MockResponse().setResponseCode(302).setHeader("Location", server.url("/login")))
            val failure = runCatching { client.defaults() }.exceptionOrNull() as HttpFailure
            assertEquals(302, failure.status)
            assertEquals(3, server.requestCount)
            for (path in listOf("/v1/defaults", "/v1/threads/thread/runs/42?after=10", "/v1/defaults")) {
                val request = server.takeRequest()
                assertEquals(path, request.path)
                assertEquals("Bearer hey-token", request.getHeader("Authorization"))
                assertEquals("test-id", request.getHeader("CF-Access-Client-Id"))
                assertEquals("test-secret", request.getHeader("CF-Access-Client-Secret"))
            }
        }
    }
}
