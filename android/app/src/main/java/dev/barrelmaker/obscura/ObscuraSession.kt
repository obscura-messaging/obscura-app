package dev.barrelmaker.obscura

import android.content.Context
import android.content.SharedPreferences
import android.util.Log
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner
import java.io.File
import java.util.Locale
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import uniffi.obscura_core.AuthState
import uniffi.obscura_core.ClientEventListener
import uniffi.obscura_core.ConnectionState
import uniffi.obscura_core.EntryModel
import uniffi.obscura_core.ObscuraClient
import uniffi.obscura_core.ObscuraClientConfig
import uniffi.obscura_core.ObscuraException
import uniffi.obscura_core.ObscuraLogger
import uniffi.obscura_core.validateUsername

/**
 * Owns the live client and forwards OS lifecycle and push wakes to it. The core
 * owns session persistence and decides when to connect and what to notify.
 */
object ObscuraSession : ObscuraLogger, ClientEventListener {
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
        fun onMessageReceived(model: EntryModel)
        fun onPeerTypingChanged(peerUserId: String, isTyping: Boolean)
        fun onPushToken(token: String)
        fun onAppStateChanged(state: AppState)
    }

    enum class AppState { ACTIVE, BACKGROUND }

    private lateinit var appContext: Context
    private val prefs: SharedPreferences by lazy {
        appContext.getSharedPreferences("obscura_session", Context.MODE_PRIVATE)
    }
    private val sessionStorage by lazy { SharedPreferencesSessionStorage(prefs) }
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private val clientMutex = Mutex()
    @Volatile private var restoreJob: Job? = null

    @Volatile var client: ObscuraClient? = null
        private set
    @Volatile private var clientUsername: String? = null
    @Volatile var appInForeground =
        ProcessLifecycleOwner.get().lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)
        private set
    @Volatile private var sink: EventSink? = null
    /** Orders presence changes with client replacement so a new client never misses one. */
    private val presenceLock = Any()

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

    override fun onMessageReceived(model: EntryModel) {
        sink?.onMessageReceived(model)
    }

    override fun onPeerTypingChanged(peerUserId: String, isTyping: Boolean) {
        sink?.onPeerTypingChanged(peerUserId, isTyping)
    }

    fun init(app: Context) {
        appContext = app.applicationContext
        android.os.Handler(android.os.Looper.getMainLooper()).post {
            ProcessLifecycleOwner.get().lifecycle.addObserver(object : DefaultLifecycleObserver {
                override fun onStart(owner: LifecycleOwner) = setForeground(true)
                override fun onStop(owner: LifecycleOwner) = setForeground(false)
            })
        }
        restoreJob = scope.launch {
            try {
                tryRestore()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Log.e(TAG, "Session restore failed", e)
            }
        }
    }

    private fun setForeground(foreground: Boolean) {
        synchronized(presenceLock) {
            appInForeground = foreground
            client?.let { forwardPresence(it, foreground) }
        }
        sink?.onAppStateChanged(if (foreground) AppState.ACTIVE else AppState.BACKGROUND)
    }

    private fun forwardPresence(c: ObscuraClient, foreground: Boolean) {
        if (foreground) c.appForegrounded() else c.appBackgrounded()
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
        restoreJob?.cancel()
        return clientMutex.withLock {
            restoreJob = null
            client?.logout()
            buildClientLocked(username)
        }
    }

    suspend fun reuseOrCreateClient(username: String): ObscuraClient {
        restoreJob?.cancel()
        return clientMutex.withLock {
            restoreJob = null
            val existing = client
            if (existing != null && clientUsername == username.lowercase(Locale.ROOT) && existing.authState() == AuthState.LOGGED_OUT) {
                return@withLock existing
            }
            client?.logout()
            buildClientLocked(username)
        }
    }

    private suspend fun buildClientLocked(username: String): ObscuraClient {
        validateUsername(username)
        destroyClientLocked(notifySink = false)
        // The server treats usernames case-insensitively; storage must identify the same account.
        val storageName = username.lowercase(Locale.ROOT)
        val dbName = "obscura_$storageName.db"
        val c = try {
            openClient(storageName, dbName)
        } catch (e: ObscuraException.DatabaseUndecryptable) {
            Log.e(TAG, "Database cannot be decrypted; discarding it", e)
            LocalKeystore.discardDatabase(appContext, storageName, dbName)
            sessionStorage.clear()
            openClient(storageName, dbName)
        } catch (e: LocalKeystore.SecretUnavailableException) {
            Log.e(TAG, "Database key unavailable; discarding it", e)
            LocalKeystore.discardDatabase(appContext, storageName, dbName)
            sessionStorage.clear()
            openClient(storageName, dbName)
        }
        synchronized(presenceLock) {
            client = c
            clientUsername = storageName
            forwardPresence(c, appInForeground)
        }
        return c
    }

    private fun openClient(storageName: String, dbName: String): ObscuraClient {
        val dbFile = appContext.getDatabasePath(dbName)
        dbFile.parentFile?.mkdirs()
        return ObscuraClient.open(
            ObscuraClientConfig(
                apiUrl = API_URL,
                databasePath = dbFile.absolutePath,
                databaseKey = LocalKeystore.databaseKey(appContext, storageName),
                deviceName = deviceName,
                attachmentCacheDir = File(appContext.cacheDir, "attachments").absolutePath,
            ),
            sessionStorage,
            OkHttpTransport(API_URL),
            this,
            this,
        )
    }

    suspend fun destroyClient(notifySink: Boolean = true) {
        restoreJob?.cancel()
        clientMutex.withLock {
            restoreJob = null
            destroyClientLocked(notifySink)
        }
    }

    private suspend fun destroyClientLocked(notifySink: Boolean) {
        val old = synchronized(presenceLock) {
            val current = client
            client = null
            clientUsername = null
            current
        }
        if (old != null) {
            old.shutdown()
        }
        if (notifySink) {
            sink?.onAuthStateChanged(AuthState.LOGGED_OUT)
            sink?.onConnectionChanged(ConnectionState.DISCONNECTED)
        }
    }

    suspend fun waitForRestore() {
        restoreJob?.join()
    }

    suspend fun tryRestore(): ObscuraClient? = clientMutex.withLock {
        client?.let { return@withLock it }
        val saved = sessionStorage.load() ?: return@withLock null
        val c = buildClientLocked(saved.username)
        if (!c.restorePersistedSession()) {
            Log.w(TAG, "No usable stored session")
        }
        c
    }

    /** Drains on an FCM wake and posts the generic notice the core chose, if any. */
    suspend fun onPushWake() {
        val c = try {
            tryRestore()
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            Log.e(TAG, "Session restore failed", e)
            null
        } ?: return
        val outcome = c.drainForPush(PUSH_DRAIN_BUDGET_MS)
        Log.d(TAG, "Push drain processed ${outcome.processed}")
        outcome.notice?.let { NotificationHelper.postGeneric(appContext, it) }
    }

    fun deliverPushToken(token: String) { sink?.onPushToken(token) }
}
