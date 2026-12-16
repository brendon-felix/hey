package dev.felixb.hey

import kotlinx.serialization.json.JsonObject
import org.junit.Assert.*
import org.junit.Test

class OutboxTest {
    @Test
    fun keepsFifoOrderAndEditsByIdentityNotText() {
        val first = QueuedReply("same prompt")
        val later = QueuedReply("same prompt")
        val tail = QueuedReply("tail")
        val queue = Outbox().enqueue(first).enqueue(later).enqueue(tail)
        assertEquals(first, queue.ready)
        assertEquals(listOf(first, tail), queue.remove(later.id).items)
        assertEquals(later, queue.remove(first.id).ready)
    }

    @Test
    fun interruptSendsNewDraftBeforeQueueAndPreservesAttachments() {
        val attachment = ChatAttachment("example.png", JsonObject(emptyMap()))
        val first = QueuedReply("first", listOf(attachment))
        val second = QueuedReply("second")
        val replacement = QueuedReply("send now")
        val queue = Outbox(listOf(first, second), paused = true).prioritize(replacement)
        assertEquals(replacement, queue.ready)
        assertEquals(first, queue.remove(replacement.id).ready)
        assertEquals(listOf(attachment), queue.items[1].attachments)
        assertEquals(listOf(replacement, first, second), queue.remove(replacement.id).restoreUnconfirmed(replacement).items)
        assertNull(queue.remove(replacement.id).restoreUnconfirmed(replacement).ready)
    }

    @Test
    fun duplicateSteeringWaitsForItsOwnDeliveryAcrossReplay() {
        val first = PendingSteer(42u, "steer", 1)
        val second = PendingSteer(42u, "steer", 2)
        assertTrue(second.stillPending(Run(prompt = "active")))
        val live = Run(prompt = "active", id = 42u, parts = listOf(ReplySection.User("steer")))
        assertFalse(first.stillPending(live))
        assertTrue(second.stillPending(live))
        assertFalse(second.stillPending(live.copy(parts = live.parts + ReplySection.User("steer"))))
        assertFalse(second.stillPending(live.copy(id = 43u)))
    }
}
