package dev.barrelmaker.obscura

import android.util.Log
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage
import kotlinx.coroutines.runBlocking

/**
 * Silent FCM push receiver. Server pushes `{ "action": "check" }` with no
 * content. This service just nudges [ObscuraSession] to drain queued
 * envelopes; the core decides which generic notice, if any, to post.
 *
 * The session is owned by the process (initialized in [MainApplication]),
 * which makes both warm and cold-start wakeups identical from our POV.
 */
class ObscuraMessagingService : FirebaseMessagingService() {

    companion object { private const val TAG = "ObscuraMessagingService" }

    @Suppress("OVERRIDE_DEPRECATION")
    override fun onNewToken(token: String) {
        ObscuraSession.deliverPushToken(token)
    }

    override fun onMessageReceived(message: RemoteMessage) {
        Log.d(TAG, "Silent push received")
        runBlocking { ObscuraSession.onPushWake() }
    }
}
