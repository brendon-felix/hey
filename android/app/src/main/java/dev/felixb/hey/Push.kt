package dev.felixb.hey

import android.content.Context
import com.google.android.gms.tasks.Task
import com.google.firebase.FirebaseApp
import com.google.firebase.installations.FirebaseInstallations
import com.google.firebase.messaging.FirebaseMessaging
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage
import java.io.IOException
import kotlin.coroutines.resume
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeoutOrNull

internal const val THREAD_EXTRA = "dev.felixb.hey.THREAD"

/** A conversation ID safe to open; intents and pushes come from outside the app. */
internal fun threadId(value: String?): String? = value?.takeIf { id ->
    id.length in 1..128 && id.all { it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' || it == '-' || it == '_' }
}

internal fun alertsEnabled(context: Context) =
    context.getSharedPreferences("activity_alerts", Context.MODE_PRIVATE).getBoolean("enabled", false)

/**
 * Turns Firebase delivery on or off and gives this phone's installation ID, which the host sends to.
 * Null in a build without Firebase, or when Google can't be reached.
 */
internal suspend fun pushId(context: Context, enabled: Boolean): String? {
    if (FirebaseApp.getApps(context).isEmpty()) return null
    return withTimeoutOrNull(15_000L) {
        val messaging = FirebaseMessaging.getInstance()
        val changed = (if (enabled) messaging.register() else messaging.unregister()).finished()
        // The host must forget this phone even if Firebase could not be told.
        if (enabled && !changed.isSuccessful) null
        else FirebaseInstallations.getInstance().id.finished().let { if (it.isSuccessful) it.result else null }
    }
}

private suspend fun <T> Task<T>.finished(): Task<T> = suspendCancellableCoroutine { waiting ->
    addOnCompleteListener { if (waiting.isActive) waiting.resume(it) }
}

class PushService : FirebaseMessagingService() {
    // Called on a worker thread.
    override fun onRegistered(installationId: String) {
        if (!alertsEnabled(this)) return
        val connection = runCatching { ConnectionStore(this).read() }.getOrNull() ?: return
        // If this fails, the app registers again the next time it opens.
        runBlocking {
            withTimeoutOrNull(15_000L) {
                try { HeyApi(connection).registerDevice(installationId) } catch (_: IOException) { }
            }
        }
    }

    override fun onMessageReceived(message: RemoteMessage) {
        if (!alertsEnabled(this)) return
        val text = message.data["message"]?.takeIf(String::isNotBlank) ?: return
        val thread = threadId(message.data["thread"])
        val activity = ActivityAlert.named(message.data["activity"])
        val notifications = ActivityNotifications(this)
        if (activity != null && thread != null) notifications.post(thread, activity)
        else notifications.push(message.messageId ?: text, message.data["title"] ?: "hey", text, thread)
    }
}
