package dev.felixb.hey

import kotlinx.coroutines.runBlocking
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class PushTest {
    @Test fun onlyPlainConversationIdsOpen() {
        assertEquals("20261226-135713993_a-b", threadId("20261226-135713993_a-b"))
        for (bad in listOf(null, "", "../x", "a b", "é", "a".repeat(129))) assertNull(threadId(bad))
    }

    @Test fun registersAndUnregistersThisPhone() = runBlocking {
        MockWebServer().use { server ->
            repeat(2) { server.enqueue(MockResponse().setResponseCode(204)) }
            val api = HeyApi(server.url("/"), "secret")
            api.registerDevice("phone")
            api.unregisterDevice("phone")
            for (method in listOf("PUT", "DELETE")) {
                val request = server.takeRequest()
                assertEquals("$method /v1/push/devices", "${request.method} ${request.path}")
                assertEquals("{\"id\":\"phone\"}", request.body.readUtf8())
            }
        }
    }
}
