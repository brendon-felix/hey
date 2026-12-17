package dev.felixb.hey

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build

internal enum class ActivityAlert(val text: String) {
    Attention("A conversation needs your attention."),
    Finished("A run finished. Open hey to see the result."),
}

// Snapshots on initial connection/reconnect are a baseline, not new events.
internal fun activityAlert(old: ThreadActivity?, next: ThreadActivity): ActivityAlert? {
    if (next.archived || old?.archived == true || next.run == null) return null
    val sameRun = old?.run == next.run
    return when {
        next.status == "asking" && (!sameRun || old.status != "asking") -> ActivityAlert.Attention
        next.status == "unseen" && (!sameRun || old.status in setOf("running", "asking")) -> ActivityAlert.Finished
        else -> null
    }
}

internal class ActivityNotifications(private val context: Context) {
    private val manager = context.getSystemService(NotificationManager::class.java)

    fun systemEnabled(): Boolean = (
        Build.VERSION.SDK_INT < 33 ||
            context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
        ) && manager.areNotificationsEnabled() &&
        manager.getNotificationChannel(CHANNEL)?.importance != NotificationManager.IMPORTANCE_NONE

    fun post(thread: String, alert: ActivityAlert) {
        if (!systemEnabled()) return
        manager.createNotificationChannel(NotificationChannel(CHANNEL, "Conversation activity",
            NotificationManager.IMPORTANCE_DEFAULT))
        val open = PendingIntent.getActivity(context, 0,
            Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP),
            PendingIntent.FLAG_IMMUTABLE)
        val notification = Notification.Builder(context, CHANNEL)
            .setSmallIcon(R.drawable.hey_notification)
            .setContentTitle("hey")
            .setContentText(alert.text)
            .setVisibility(Notification.VISIBILITY_PRIVATE)
            .setContentIntent(open)
            .setAutoCancel(true)
            .build()
        // Permission can be revoked between checking and posting.
        try { manager.notify(thread, 1, notification) } catch (_: SecurityException) { }
    }

    fun clear() = manager.cancelAll()

    private companion object {
        const val CHANNEL = "conversation_activity"
    }
}
