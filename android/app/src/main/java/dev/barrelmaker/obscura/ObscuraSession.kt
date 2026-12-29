package dev.barrelmaker.obscura

import android.content.Context
import android.content.SharedPreferences
import android.util.Log
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner
import java.io.File
import uniffi.obscura_core.AccountStorageHost
import uniffi.obscura_core.AuthState
import uniffi.obscura_core.ClientEventListener
import uniffi.obscura_core.ConnectionState
import uniffi.obscura_core.ContentKind
import uniffi.obscura_core.ObscuraClient
import uniffi.obscura_core.ObscuraException
import uniffi.obscura_core.ObscuraLogger
import uniffi.obscura_core.PushPlatform
import uniffi.obscura_core.SessionManager
import uniffi.obscura_core.SessionManagerConfig
import uniffi.obscura_core.SessionManagerListener

/**
 * Thin Android adapter over the core's [SessionManager]: wires Android storage paths,
 * [LocalKeystore] keys, process lifecycle presence, and FCM push wakes.
 */
object ObscuraSession : ObscuraLogger, ClientEventListener, SessionManagerListener {
    private const val TAG = "ObscuraSession"
    private const val API_URL = BuildConfig.OBSCURA_API_URL
    /** FCM expects onMessageReceived to finish promptly; the drain ends sooner once idle. */
    private const val PUSH_DRAIN_BUDGET_MS = 25_000L
    /** This device's name on the account, shown in device lists and on the primary when linking. */
    val deviceName: String = android.os.Build.MODEL

    interface EventSink {
        fun onConnectionChanged(state: ConnectionState)
        fun onAuthStateChanged(state: AuthState)
        fun onFriendsChanged()
        fun onIdentityChanged()
        fun onContentReceived(kind: ContentKind)
        fun onDeliveryChanged(kind: ContentKind)
        fun onContentErased(kind: ContentKind)
        fun onPeerTypingChanged(peerUserId: String, isTyping: Boolean)
        fun onPushToken(token: String)
        fun onAppStateChanged(state: AppState)
    }

    enum class AppState { ACTIVE, BACKGROUND }

    private class AndroidAccountStorageHost(private val context: Context) : AccountStorageHost {
        private fun dbName(account: String) = "obscura_$account.db"

        override fun databasePath(account: String): String {
            val dbFile = context.getDatabasePath(dbName(account))
            dbFile.parentFile?.mkdirs()
            return dbFile.absolutePath
        }

        override fun databaseKey(account: String): ByteArray =
            try {
                LocalKeystore.databaseKey(context, account)
            } catch (e: LocalKeystore.SecretUnavailableException) {
                throw ObscuraException.DatabaseUndecryptable(e.message ?: "Database key unavailable")
            }

        override fun discardAccountStorage(account: String) {
            LocalKeystore.discardDatabase(context, account, dbName(account))
        }

        override fun storedAccounts(): List<String> =
            context.databaseList()
                .filter { it.startsWith("obscura_") && it.endsWith(".db") }
                .map { it.removePrefix("obscura_").removeSuffix(".db") }

        override fun onDatabaseOpened(path: String) = Unit
    }

    private lateinit var appContext: Context
    private lateinit var manager: SessionManager
    private val prefs: SharedPreferences by lazy {
        appContext.getSharedPreferences("obscura_session", Context.MODE_PRIVATE)
    }
    private val sessionStorage by lazy { SharedPreferencesSessionStorage(prefs) }

    @Volatile var client: ObscuraClient? = null
        private set
    @Volatile var appInForeground =
        ProcessLifecycleOwner.get().lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)
        private set
    @Volatile private var sink: EventSink? = null

    val logger: ObscuraLogger = this

    override fun log(message: String) { Log.d(TAG, message) }
    override fun decryptFailed(reason: String) { Log.w(TAG, "decrypt failed: $reason") }
    override fun ackFailed(reason: String) { Log.w(TAG, "ack failed: $reason") }
    override fun tokenRefreshFailed(attempt: Int, reason: String) { Log.e(TAG, "token refresh failed ($attempt): $reason") }
    override fun preKeySyncFailed(reason: String) { Log.w(TAG, "prekey sync failed: $reason") }
    override fun identityChanged() { Log.w(TAG, "identity changed for a peer") }
    override fun sessionEstablishFailed(reason: String) { Log.w(TAG, "session establish failed: $reason") }
    override fun databaseError(store: String, operation: String, reason: String) { Log.e(TAG, "db error $store.$operation: $reason") }

    override fun onConnectionStateChanged(state: ConnectionState) {
        sink?.onConnectionChanged(state)
    }

    override fun onAuthStateChanged(state: AuthState) {
        sink?.onAuthStateChanged(state)
    }

    override fun onFriendsChanged() {
        sink?.onFriendsChanged()
    }

    override fun onIdentityChanged() {
        sink?.onIdentityChanged()
    }

    /** Notices come from [onPushWake]'s drain outcome, not per event. */
    override fun onFriendRequestReceived() {}

    override fun onContentReceived(kind: ContentKind) {
        sink?.onContentReceived(kind)
    }

    override fun onDeliveryChanged(kind: ContentKind) {
        sink?.onDeliveryChanged(kind)
    }

    override fun onContentErased(kind: ContentKind) {
        sink?.onContentErased(kind)
    }

    override fun onPeerTypingChanged(peerUserId: String, isTyping: Boolean) {
        sink?.onPeerTypingChanged(peerUserId, isTyping)
    }

    override fun onClientReplaced(client: ObscuraClient?) {
        this.client = client
        if (client == null) {
            sink?.onAuthStateChanged(AuthState.LOGGED_OUT)
            sink?.onConnectionChanged(ConnectionState.DISCONNECTED)
        }
    }

    fun init(app: Context) {
        appContext = app.applicationContext
        manager = SessionManager(
            SessionManagerConfig(
                apiUrl = API_URL,
                deviceName = deviceName,
                attachmentCacheDir = File(appContext.cacheDir, "attachments").absolutePath,
                pushPlatform = PushPlatform.FCM,
            ),
            AndroidAccountStorageHost(appContext),
            sessionStorage,
            OkHttpTransport(API_URL),
            this,
            this,
            this,
            appInForeground,
        )
        android.os.Handler(android.os.Looper.getMainLooper()).post {
            ProcessLifecycleOwner.get().lifecycle.addObserver(object : DefaultLifecycleObserver {
                override fun onStart(owner: LifecycleOwner) = setForeground(true)
                override fun onStop(owner: LifecycleOwner) = setForeground(false)
            })
        }
        manager.startRestore()
    }

    private fun setForeground(foreground: Boolean) {
        appInForeground = foreground
        if (foreground) manager.appForegrounded() else manager.appBackgrounded()
        sink?.onAppStateChanged(if (foreground) AppState.ACTIVE else AppState.BACKGROUND)
    }

    fun bindEventSink(s: EventSink) {
        sink = s
        s.onAppStateChanged(if (appInForeground) AppState.ACTIVE else AppState.BACKGROUND)
        s.onAuthStateChanged(client?.authState() ?: AuthState.LOGGED_OUT)
        s.onConnectionChanged(client?.connectionState() ?: ConnectionState.DISCONNECTED)
        s.onFriendsChanged()
    }

    fun unbindEventSink(s: EventSink) {
        if (sink === s) sink = null
    }

    suspend fun createClient(username: String): ObscuraClient {
        val fallback = manager.replaceClient(username)
        return client ?: fallback
    }

    suspend fun reuseOrCreateClient(username: String): ObscuraClient {
        val fallback = manager.reuseOrReplaceClient(username)
        return client ?: fallback
    }

    suspend fun destroyClient(@Suppress("UNUSED_PARAMETER") notifySink: Boolean = true) {
        manager.discardClient()
    }

    suspend fun waitForRestore() {
        manager.waitForRestore()
    }

    /** Drains on an FCM wake and posts the generic notice the core chose, if any. */
    suspend fun onPushWake() {
        val outcome = manager.drainForPush(PUSH_DRAIN_BUDGET_MS) ?: return
        Log.d(TAG, "Push drain processed ${outcome.processed}")
        outcome.notice?.let { NotificationHelper.postGeneric(appContext, it) }
    }

    fun deliverPushToken(token: String) { sink?.onPushToken(token) }
}
