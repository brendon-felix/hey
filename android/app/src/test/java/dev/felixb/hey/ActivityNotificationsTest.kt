package dev.felixb.hey

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ActivityNotificationsTest {
    private fun activity(status: String, run: ULong? = 1uL, archived: Boolean = false) =
        ThreadActivity(run, status, archived)

    @Test fun `only a new attention state triggers an alert`() {
        val asking = activity("asking")
        assertEquals(ActivityAlert.Attention, activityAlert(activity("running"), asking))
        assertEquals(ActivityAlert.Attention, activityAlert(null, asking))
        assertEquals(ActivityAlert.Attention, activityAlert(activity("asking", 2uL), asking))
        assertNull(activityAlert(asking, asking))
        assertNull(activityAlert(activity("running"), activity("asking", archived = true)))
    }

    @Test fun `pushes name the activity they are about`() {
        assertEquals(ActivityAlert.Attention, ActivityAlert.named("attention"))
        assertEquals(ActivityAlert.Finished, ActivityAlert.named("finished"))
        for (other in listOf(null, "", "other")) assertNull(ActivityAlert.named(other))
    }

    @Test fun `nothing alerts of what happened while a client was focused`() {
        for (status in listOf("asking", "unseen"))
            assertNull(activityAlert(activity("running"), activity(status).copy(attended = true)))
    }

    @Test fun `unseen completions include short runs but not repeats or viewed results`() {
        val done = activity("unseen")
        assertEquals(ActivityAlert.Finished, activityAlert(activity("running"), done))
        assertEquals(ActivityAlert.Finished, activityAlert(activity("asking"), done))
        assertEquals(ActivityAlert.Finished, activityAlert(null, done))
        assertEquals(ActivityAlert.Finished, activityAlert(activity("unseen", 2uL), done))
        assertNull(activityAlert(done, done))
        assertNull(activityAlert(activity("idle"), done))
        assertNull(activityAlert(activity("running"), activity("idle")))
        assertNull(activityAlert(activity("running"), activity("unseen", run = null)))
    }
}
