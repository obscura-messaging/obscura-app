use std::mem;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio_util::sync::CancellationToken;

use crate::auth::validate_username;
use crate::client::ObscuraClient;
use crate::crypto::attachment;
use crate::error::ObscuraError;
use crate::expiry;
use crate::lifecycle::PushDrainOutcome;
use crate::network::transport::{ClientEventListener, ObscuraLogger, SessionStorage, Transport};
use crate::redact::RedactingLogger;
use crate::runtime::Clock;
use crate::store::DbHandle;
use crate::types::{AuthState, ObscuraClientConfig, PushPlatform};

/// How long a suspend waits for deliveries under way: long enough for most uploads, and within the
/// 30 seconds or so that iOS gives a background task.
const SUSPEND_DELIVERY_GRACE: Duration = Duration::from_secs(20);

#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct SessionManagerConfig {
    pub api_url: String,
    pub device_name: String,
    pub attachment_cache_dir: Option<String>,
    pub push_platform: PushPlatform,
}

/// Platform-specific account database path, key material, and file-protection hooks.
#[uniffi::export(with_foreign)]
pub trait AccountStorageHost: Send + Sync {
    /// Returns the on-device database path for a normalized (lowercase) account name, creating any
    /// parent directories needed.
    fn database_path(&self, account: String) -> Result<String, ObscuraError>;

    /// Returns the 32-byte SQLCipher key for `account`, creating one on first use.
    ///
    /// Return [`ObscuraError::DatabaseUndecryptable`] when stored key material is permanently
    /// unreadable so [`SessionManager`] runs the standard account-storage recovery path.
    fn database_key(&self, account: String) -> Result<Vec<u8>, ObscuraError>;

    /// Deletes the database files and key material for `account` during recovery.
    fn discard_account_storage(&self, account: String);

    /// Every account with a database on this device, signed in or not, so that what expires in
    /// one nobody is signed in to is erased too.
    fn stored_accounts(&self) -> Vec<String>;

    /// Invoked immediately after the database at `path` is opened (e.g. to apply iOS file
    /// protection attributes).
    fn on_database_opened(&self, path: String);
}

/// Receives notifications whenever the active [`ObscuraClient`] changes.
#[uniffi::export(with_foreign)]
pub trait SessionManagerListener: Send + Sync {
    fn on_client_replaced(&self, client: Option<Arc<ObscuraClient>>);
}

#[derive(Clone)]
struct LiveClient {
    username: String,
    client: Arc<ObscuraClient>,
}

enum ClientState {
    Closed,
    /// An authenticated client was shut down for iOS suspension; the UI still shows it signed in.
    Suspended,
    Live(LiveClient),
}

struct RestoreHandle {
    cancel: CancellationToken,
    done_rx: watch::Receiver<bool>,
}

impl RestoreHandle {
    async fn cancel_and_wait(mut self) {
        self.cancel.cancel();
        let _ = self.done_rx.wait_for(|&done| done).await;
    }
}

struct RestoreDoneGuard(watch::Sender<bool>);

impl Drop for RestoreDoneGuard {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}

struct SessionManagerInner {
    config: SessionManagerConfig,
    storage_host: Arc<dyn AccountStorageHost>,
    session_storage: Arc<dyn SessionStorage>,
    transport: Arc<dyn Transport>,
    logger: Arc<dyn ObscuraLogger>,
    event_listener: Arc<dyn ClientEventListener>,
    manager_listener: Option<Arc<dyn SessionManagerListener>>,
    clock: Clock,
    lifecycle_mutex: AsyncMutex<()>,
    /// Replaced only while `lifecycle_mutex` is held.
    state: Mutex<ClientState>,
    /// Written only under the `state` lock, so that a client being installed cannot miss a change.
    app_in_foreground: AtomicBool,
    restore_handle: Mutex<Option<RestoreHandle>>,
}

impl SessionManagerInner {
    fn state(&self) -> MutexGuard<'_, ClientState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn live_entry(&self) -> Option<LiveClient> {
        match &*self.state() {
            ClientState::Live(entry) => Some(entry.clone()),
            ClientState::Closed | ClientState::Suspended => None,
        }
    }

    fn current_client(&self) -> Option<Arc<ObscuraClient>> {
        self.live_entry().map(|entry| entry.client)
    }

    /// Returns the previous state.
    fn replace_state(&self, next: ClientState) -> ClientState {
        mem::replace(&mut *self.state(), next)
    }

    /// Returns the previous state.
    fn install_live(&self, username: String, client: Arc<ObscuraClient>) -> ClientState {
        let mut state = self.state();
        forward_presence(&client, self.app_in_foreground.load(Ordering::SeqCst));
        mem::replace(
            &mut *state,
            ClientState::Live(LiveClient { username, client }),
        )
    }

    fn set_foreground(&self, foreground: bool) {
        let state = self.state();
        self.app_in_foreground.store(foreground, Ordering::SeqCst);
        if let ClientState::Live(entry) = &*state {
            forward_presence(&entry.client, foreground);
        }
    }

    fn notify_client_replaced(&self, client: Option<Arc<ObscuraClient>>) {
        if let Some(ref listener) = self.manager_listener {
            listener.on_client_replaced(client);
        }
    }

    fn open_account_client(&self, storage_name: &str) -> Result<Arc<ObscuraClient>, ObscuraError> {
        match self.try_open_account_client(storage_name) {
            Ok(client) => Ok(client),
            Err(ObscuraError::DatabaseUndecryptable { reason }) => {
                self.logger.log(format!(
                    "Database cannot be decrypted ({reason}); discarding account storage"
                ));
                self.storage_host
                    .discard_account_storage(storage_name.to_owned());
                if let Some(ref cache_dir) = self.config.attachment_cache_dir
                    && let Err(e) = attachment::purge_all_cached(Path::new(cache_dir))
                {
                    self.logger.log(format!(
                        "Failed to purge attachment cache during recovery: {e}"
                    ));
                }
                if let Err(e) = self.session_storage.clear() {
                    self.logger.log(format!(
                        "Failed to clear session storage during recovery: {e}"
                    ));
                }
                self.try_open_account_client(storage_name)
            }
            Err(e) => Err(e),
        }
    }

    fn try_open_account_client(
        &self,
        storage_name: &str,
    ) -> Result<Arc<ObscuraClient>, ObscuraError> {
        let db_path = self.storage_host.database_path(storage_name.to_owned())?;
        let db_key = self.storage_host.database_key(storage_name.to_owned())?;
        let config = ObscuraClientConfig {
            api_url: self.config.api_url.clone(),
            database_path: Some(db_path.clone()),
            database_key: db_key,
            device_name: self.config.device_name.clone(),
            attachment_cache_dir: self.config.attachment_cache_dir.clone(),
            push_platform: self.config.push_platform,
        };
        let client = ObscuraClient::open_with_clock(
            config,
            Arc::clone(&self.session_storage),
            Arc::clone(&self.transport),
            Arc::clone(&self.logger),
            Arc::clone(&self.event_listener),
            Arc::clone(&self.clock),
        )?;
        self.storage_host.on_database_opened(db_path);
        Ok(client)
    }

    async fn replace_client_locked(
        &self,
        username: &str,
    ) -> Result<Arc<ObscuraClient>, ObscuraError> {
        let previous = self.replace_state(ClientState::Closed);
        let ui_has_client = !matches!(previous, ClientState::Closed);
        if let ClientState::Live(prev) = previous {
            let logout_res = prev.client.logout().await;
            prev.client.shutdown().await;
            if let Err(e) = logout_res {
                self.notify_client_replaced(None);
                return Err(e);
            }
        }
        let storage_name = username.to_lowercase();
        let next = match self.open_account_client(&storage_name) {
            Ok(client) => client,
            Err(e) => {
                if ui_has_client {
                    self.notify_client_replaced(None);
                }
                return Err(e);
            }
        };
        self.install_live(storage_name, Arc::clone(&next));
        self.notify_client_replaced(Some(Arc::clone(&next)));
        Ok(next)
    }

    /// Opens the client of the persisted session, or logs why there is none to restore.
    fn open_saved_client(&self) -> Option<(String, Arc<ObscuraClient>)> {
        let opened = self.session_storage.load().and_then(|saved| {
            let Some(saved) = saved else { return Ok(None) };
            validate_username(&saved.username)?;
            let storage_name = saved.username.to_lowercase();
            let client = self.open_account_client(&storage_name)?;
            Ok(Some((storage_name, client)))
        });
        opened.unwrap_or_else(|e| {
            self.logger.log(format!("Session restore failed: {e}"));
            None
        })
    }

    async fn restore_locked(&self, cancel: &CancellationToken) -> Option<Arc<ObscuraClient>> {
        if cancel.is_cancelled() {
            return None;
        }
        if let Some(existing) = self.current_client() {
            return Some(existing);
        }
        let Some((storage_name, opened)) = self.open_saved_client() else {
            if let ClientState::Suspended = self.replace_state(ClientState::Closed) {
                self.notify_client_replaced(None);
            }
            return None;
        };
        if cancel.is_cancelled() {
            opened.shutdown().await;
            return None;
        }
        let before = self.install_live(storage_name, Arc::clone(&opened));
        let restored = tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            restored = opened.restore_persisted_session() => {
                (!cancel.is_cancelled()).then_some(restored)
            }
        };
        let Some(restored) = restored else {
            // The UI was told nothing, so a suspended client still counts as suspended.
            self.replace_state(before);
            opened.shutdown().await;
            return None;
        };
        if !restored {
            self.logger.log("No usable stored session".to_owned());
        }
        self.notify_client_replaced(Some(Arc::clone(&opened)));
        Some(opened)
    }

    async fn sweep_closed_accounts_locked(&self, cancel: &CancellationToken) {
        let live = self.live_entry().map(|entry| entry.username);
        for account in self.storage_host.stored_accounts() {
            if cancel.is_cancelled() {
                return;
            }
            if live.as_ref() != Some(&account)
                && let Err(e) = self.sweep_closed_account(account).await
            {
                self.logger
                    .log(format!("Sweeping a signed-out account failed: {e}"));
            }
        }
    }

    async fn sweep_closed_account(&self, account: String) -> Result<(), ObscuraError> {
        let path = self.storage_host.database_path(account.clone())?;
        let key = self.storage_host.database_key(account)?;
        let db = DbHandle::open(Some(&path), &key, None)?;
        self.storage_host.on_database_opened(path);
        let cache_dir = self.config.attachment_cache_dir.as_deref().map(Path::new);
        let swept = expiry::sweep(&db, cache_dir, (self.clock)(), |m| self.logger.log(m)).await;
        db.shutdown().await;
        swept
    }

    async fn cancel_and_wait_restore(&self) {
        let handle = self
            .restore_handle
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(handle) = handle {
            handle.cancel_and_wait().await;
        }
    }
}

fn forward_presence(client: &ObscuraClient, foreground: bool) {
    if foreground {
        client.app_foregrounded();
    } else {
        client.app_backgrounded();
    }
}

/// Owns the active [`ObscuraClient`] and serializes restore, account switching, recovery,
/// presence forwarding, and push wakes across both mobile platforms.
#[derive(uniffi::Object)]
pub struct SessionManager {
    inner: Arc<SessionManagerInner>,
}

#[uniffi::export(async_runtime = "tokio")]
impl SessionManager {
    #[uniffi::constructor]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: SessionManagerConfig,
        storage_host: Arc<dyn AccountStorageHost>,
        session_storage: Arc<dyn SessionStorage>,
        transport: Arc<dyn Transport>,
        logger: Arc<dyn ObscuraLogger>,
        event_listener: Arc<dyn ClientEventListener>,
        manager_listener: Option<Arc<dyn SessionManagerListener>>,
        initial_foreground: bool,
    ) -> Arc<Self> {
        Self::new_with_clock(
            config,
            storage_host,
            session_storage,
            transport,
            logger,
            event_listener,
            manager_listener,
            initial_foreground,
            Arc::new(crate::runtime::now_ms),
        )
    }

    /// Starts restoring any persisted session in the background. Safe to call synchronously at app
    /// startup; subsequent calls while a restore is already in progress are no-ops.
    pub fn start_restore(&self) {
        let mut slot = self
            .inner
            .restore_handle
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(ref existing) = *slot
            && !*existing.done_rx.borrow()
        {
            return;
        }
        let cancel = CancellationToken::new();
        let (done_tx, done_rx) = watch::channel(false);
        *slot = Some(RestoreHandle {
            cancel: cancel.clone(),
            done_rx,
        });
        drop(slot);

        let inner = Arc::clone(&self.inner);
        crate::runtime::spawn(async move {
            let done = RestoreDoneGuard(done_tx);
            let _guard = inner.lifecycle_mutex.lock().await;
            let _ = inner.restore_locked(&cancel).await;
            drop(done);
            inner.sweep_closed_accounts_locked(&cancel).await;
        });
    }

    /// Waits for any in-flight background restore started by [`SessionManager::start_restore`].
    pub async fn wait_for_restore(&self) {
        let rx = self
            .inner
            .restore_handle
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|h| h.done_rx.clone());
        if let Some(mut rx) = rx {
            let _ = rx.wait_for(|&done| done).await;
        }
    }

    /// Non-blocking snapshot of the currently active client, if any.
    pub fn current_client(&self) -> Option<Arc<ObscuraClient>> {
        self.inner.current_client()
    }

    /// Waits for any in-flight restore and returns the active client, or `NotAuthenticated`.
    pub async fn ready_client(&self) -> Result<Arc<ObscuraClient>, ObscuraError> {
        self.wait_for_restore().await;
        self.current_client().ok_or(ObscuraError::NotAuthenticated)
    }

    /// Cancels any in-flight restore, logs out and shuts down the current client, and opens a
    /// fresh client for `username`.
    pub async fn replace_client(
        &self,
        username: String,
    ) -> Result<Arc<ObscuraClient>, ObscuraError> {
        validate_username(&username)?;
        self.inner.cancel_and_wait_restore().await;
        let _guard = self.inner.lifecycle_mutex.lock().await;
        self.inner.replace_client_locked(&username).await
    }

    /// Reuses the current client if it already belongs to `username` (case-insensitively) and is
    /// logged out; otherwise replaces it.
    pub async fn reuse_or_replace_client(
        &self,
        username: String,
    ) -> Result<Arc<ObscuraClient>, ObscuraError> {
        validate_username(&username)?;
        self.inner.cancel_and_wait_restore().await;
        let _guard = self.inner.lifecycle_mutex.lock().await;
        let storage_name = username.to_lowercase();
        if let Some(existing) = self.inner.live_entry()
            && existing.username == storage_name
            && existing.client.auth_state() == AuthState::LoggedOut
        {
            return Ok(existing.client);
        }
        self.inner.replace_client_locked(&username).await
    }

    /// Cancels any in-flight restore and shuts down the current client without logging out.
    pub async fn discard_client(&self) {
        self.inner.cancel_and_wait_restore().await;
        let _guard = self.inner.lifecycle_mutex.lock().await;
        if let ClientState::Live(prev) = self.inner.replace_state(ClientState::Closed) {
            prev.client.shutdown().await;
        }
        self.inner.notify_client_replaced(None);
    }

    /// Cancels any in-flight restore and shuts down the current client while backgrounded so
    /// SQLite WAL/SHM file locks are released before iOS suspends the process.
    ///
    /// For an authenticated client, this does not notify the manager listener with `None` so the
    /// UI remains signed in and reopens via [`SessionManager::start_restore`] on foreground (or
    /// notifies `None` if restore later finds no persisted session). For a logged-out client, it
    /// notifies `None` immediately so stale UI state is cleared. No-ops if the app has already
    /// returned to the foreground.
    pub async fn suspend_client(&self) {
        let handle = {
            let mut slot = self
                .inner
                .restore_handle
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if self.inner.app_in_foreground.load(Ordering::Acquire) {
                return;
            }
            slot.take()
        };
        if let Some(handle) = handle {
            handle.cancel_and_wait().await;
        }
        if let Some(client) = self.inner.current_client() {
            client.wait_for_delivery(SUSPEND_DELIVERY_GRACE).await;
        }
        let _guard = self.inner.lifecycle_mutex.lock().await;
        if self.inner.app_in_foreground.load(Ordering::Acquire) {
            return;
        }
        let Some(prev) = self.inner.live_entry() else {
            return;
        };
        self.inner.replace_state(ClientState::Closed);
        let auth_state = prev.client.auth_state();
        prev.client.sweep_expired().await;
        prev.client.shutdown().await;
        match auth_state {
            AuthState::Authenticated => {
                self.inner.replace_state(ClientState::Suspended);
            }
            AuthState::LoggedOut => self.inner.notify_client_replaced(None),
        }
    }

    /// Ensures the persisted session (if any) is restored and drains queued envelopes within
    /// `budget_ms`. Returns `None` if no session is available.
    pub async fn drain_for_push(&self, budget_ms: i64) -> Option<PushDrainOutcome> {
        self.wait_for_restore().await;
        let client = {
            let _guard = self.inner.lifecycle_mutex.lock().await;
            self.inner.restore_locked(&CancellationToken::new()).await
        }?;
        Some(client.drain_for_push(budget_ms).await)
    }

    /// Marks the app as foregrounded and forwards presence atomically to the active client.
    pub fn app_foregrounded(&self) {
        self.inner.set_foreground(true);
    }

    /// Marks the app as backgrounded and forwards presence atomically to the active client.
    pub fn app_backgrounded(&self) {
        self.inner.set_foreground(false);
    }
}

impl SessionManager {
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_clock(
        config: SessionManagerConfig,
        storage_host: Arc<dyn AccountStorageHost>,
        session_storage: Arc<dyn SessionStorage>,
        transport: Arc<dyn Transport>,
        logger: Arc<dyn ObscuraLogger>,
        event_listener: Arc<dyn ClientEventListener>,
        manager_listener: Option<Arc<dyn SessionManagerListener>>,
        initial_foreground: bool,
        clock: Clock,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(SessionManagerInner {
                config,
                storage_host,
                session_storage,
                transport,
                logger: RedactingLogger::wrap(logger),
                event_listener,
                manager_listener,
                clock,
                lifecycle_mutex: AsyncMutex::new(()),
                state: Mutex::new(ClientState::Closed),
                app_in_foreground: AtomicBool::new(initial_foreground),
                restore_handle: Mutex::new(None),
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use libsignal_protocol::IdentityKeyPair;
    use tempfile::TempDir;
    use tokio::sync::Notify;

    use crate::entry::{Entry, EntryBody};
    use crate::network::transport::{
        HttpRequest, HttpResponse, PersistedSession, WebSocketHandle, WebSocketSink,
    };
    use crate::store::content_store;
    use crate::store::device_store::{self, LocalDevice};
    use crate::store::signal_store::SignalStore;
    use crate::types::{ConnectionState, ContentKind, MAX_EPHEMERAL_AGE_MS};

    struct NoopLogger;
    impl ObscuraLogger for NoopLogger {
        fn log(&self, _: String) {}
        fn decrypt_failed(&self, _: String) {}
        fn ack_failed(&self, _: String) {}
        fn token_refresh_failed(&self, _: i32, _: String) {}
        fn pre_key_sync_failed(&self, _: String) {}
        fn identity_changed(&self) {}
        fn session_establish_failed(&self, _: String) {}
        fn database_error(&self, _: String, _: String, _: String) {}
    }

    struct NoopEventListener;
    impl ClientEventListener for NoopEventListener {
        fn on_connection_state_changed(&self, _: ConnectionState) {}
        fn on_auth_state_changed(&self, _: AuthState) {}
        fn on_friends_changed(&self) {}
        fn on_identity_changed(&self) {}
        fn on_friend_request_received(&self) {}
        fn on_content_received(&self, _: ContentKind) {}
        fn on_delivery_changed(&self, _: ContentKind) {}
        fn on_content_erased(&self, _: ContentKind) {}
        fn on_peer_typing_changed(&self, _: String, _: bool) {}
    }

    struct MemorySessionStorage {
        session: Mutex<Option<PersistedSession>>,
        clear_count: AtomicUsize,
        fail_clear: AtomicBool,
    }

    impl MemorySessionStorage {
        fn new(initial: Option<PersistedSession>) -> Arc<Self> {
            Arc::new(Self {
                session: Mutex::new(initial),
                clear_count: AtomicUsize::new(0),
                fail_clear: AtomicBool::new(false),
            })
        }
    }

    impl SessionStorage for MemorySessionStorage {
        fn save(&self, session: PersistedSession) -> Result<(), ObscuraError> {
            *self.session.lock().unwrap() = Some(session);
            Ok(())
        }

        fn load(&self) -> Result<Option<PersistedSession>, ObscuraError> {
            Ok(self.session.lock().unwrap().clone())
        }

        fn clear(&self) -> Result<(), ObscuraError> {
            self.clear_count.fetch_add(1, Ordering::SeqCst);
            if self.fail_clear.load(Ordering::SeqCst) {
                return Err(ObscuraError::storage("simulated storage error"));
            }
            *self.session.lock().unwrap() = None;
            Ok(())
        }
    }

    struct NoopWsHandle;
    impl WebSocketHandle for NoopWsHandle {
        fn send(&self, _: Vec<u8>) -> Result<(), ObscuraError> {
            Ok(())
        }
        fn close_socket(&self) {}
    }

    struct MockTransport {
        block_http: Option<(Arc<Notify>, Arc<Notify>)>,
        http_calls: AtomicUsize,
        ws_opens: AtomicUsize,
    }

    impl MockTransport {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                block_http: None,
                http_calls: AtomicUsize::new(0),
                ws_opens: AtomicUsize::new(0),
            })
        }

        fn blocking() -> (Arc<Self>, Arc<Notify>, Arc<Notify>) {
            let started = Arc::new(Notify::new());
            let release = Arc::new(Notify::new());
            let transport = Arc::new(Self {
                block_http: Some((Arc::clone(&started), Arc::clone(&release))),
                http_calls: AtomicUsize::new(0),
                ws_opens: AtomicUsize::new(0),
            });
            (transport, started, release)
        }
    }

    #[async_trait]
    impl Transport for MockTransport {
        async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ObscuraError> {
            self.http_calls.fetch_add(1, Ordering::SeqCst);
            if let Some((ref started, ref release)) = self.block_http {
                started.notify_one();
                release.notified().await;
            }
            if request.url.ends_with("/v1/gateway/ticket") {
                return Ok(HttpResponse {
                    status: 200,
                    body: br#"{"ticket":"tkt_test"}"#.to_vec(),
                    retry_after: None,
                });
            }
            Ok(HttpResponse {
                status: 200,
                body: Vec::new(),
                retry_after: None,
            })
        }

        fn open_websocket(
            &self,
            _url: String,
            sink: Arc<WebSocketSink>,
        ) -> Result<Arc<dyn WebSocketHandle>, ObscuraError> {
            self.ws_opens.fetch_add(1, Ordering::SeqCst);
            sink.on_open();
            Ok(Arc::new(NoopWsHandle))
        }
    }

    struct TestStorageHost {
        root: PathBuf,
        keys: Mutex<HashMap<String, Vec<u8>>>,
        fail_key_undecryptable: AtomicUsize,
        fail_key_storage_error: AtomicBool,
        discard_count: AtomicUsize,
        opened_paths: Mutex<Vec<String>>,
    }

    impl TestStorageHost {
        fn new(root: PathBuf) -> Arc<Self> {
            Arc::new(Self {
                root,
                keys: Mutex::new(HashMap::new()),
                fail_key_undecryptable: AtomicUsize::new(0),
                fail_key_storage_error: AtomicBool::new(false),
                discard_count: AtomicUsize::new(0),
                opened_paths: Mutex::new(Vec::new()),
            })
        }

        fn db_path_for(&self, account: &str) -> PathBuf {
            self.root.join(format!("obscura_{account}.db"))
        }

        fn set_key(&self, account: &str, key: Vec<u8>) {
            self.keys.lock().unwrap().insert(account.to_owned(), key);
        }
    }

    impl AccountStorageHost for TestStorageHost {
        fn database_path(&self, account: String) -> Result<String, ObscuraError> {
            let path = self.db_path_for(&account);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|e| ObscuraError::storage(e.to_string()))?;
            }
            Ok(path.to_string_lossy().into_owned())
        }

        fn database_key(&self, account: String) -> Result<Vec<u8>, ObscuraError> {
            if self.fail_key_storage_error.load(Ordering::SeqCst) {
                return Err(ObscuraError::storage("simulated storage error"));
            }
            let remaining = self.fail_key_undecryptable.load(Ordering::SeqCst);
            if remaining > 0
                && self
                    .fail_key_undecryptable
                    .compare_exchange(remaining, remaining - 1, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            {
                return Err(ObscuraError::DatabaseUndecryptable {
                    reason: "simulated missing keystore key".to_owned(),
                });
            }
            let mut keys = self.keys.lock().unwrap();
            Ok(keys
                .entry(account)
                .or_insert_with(|| vec![0x42; 32])
                .clone())
        }

        fn discard_account_storage(&self, account: String) {
            self.discard_count.fetch_add(1, Ordering::SeqCst);
            self.keys.lock().unwrap().remove(&account);
            let path = self.db_path_for(&account);
            let _ = fs::remove_file(&path);
            let _ = fs::remove_file(format!("{}-wal", path.display()));
            let _ = fs::remove_file(format!("{}-shm", path.display()));
        }

        fn stored_accounts(&self) -> Vec<String> {
            let mut accounts: Vec<_> = self.keys.lock().unwrap().keys().cloned().collect();
            accounts.retain(|account| self.db_path_for(account).exists());
            accounts
        }

        fn on_database_opened(&self, path: String) {
            self.opened_paths.lock().unwrap().push(path);
        }
    }

    struct RecordingListener {
        events: Mutex<Vec<Option<AuthState>>>,
    }

    impl RecordingListener {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                events: Mutex::new(Vec::new()),
            })
        }

        fn snapshot(&self) -> Vec<Option<AuthState>> {
            self.events.lock().unwrap().clone()
        }
    }

    impl SessionManagerListener for RecordingListener {
        fn on_client_replaced(&self, client: Option<Arc<ObscuraClient>>) {
            self.events
                .lock()
                .unwrap()
                .push(client.map(|c| c.auth_state()));
        }
    }

    fn sample_session(username: &str, expires_at: i64) -> PersistedSession {
        PersistedSession {
            token: "tok-valid".to_owned(),
            refresh_token: "ref-valid".to_owned(),
            expires_at,
            user_id: "11111111-1111-4111-8111-111111111111".to_owned(),
            device_id: "22222222-2222-4222-8222-222222222222".to_owned(),
            username: username.to_owned(),
        }
    }

    fn make_manager(
        dir: &TempDir,
        host: Arc<TestStorageHost>,
        storage: Arc<MemorySessionStorage>,
        transport: Arc<dyn Transport>,
        listener: Arc<RecordingListener>,
        now_ms: i64,
    ) -> Arc<SessionManager> {
        let cache_dir = dir.path().join("attachments");
        SessionManager::new_with_clock(
            SessionManagerConfig {
                api_url: "https://api.example.test".to_owned(),
                device_name: "TestDevice".to_owned(),
                attachment_cache_dir: Some(cache_dir.to_string_lossy().into_owned()),
                push_platform: PushPlatform::Fcm,
            },
            host,
            storage,
            transport,
            Arc::new(NoopLogger),
            Arc::new(NoopEventListener),
            Some(listener),
            false,
            Arc::new(move || now_ms),
        )
    }

    async fn seed_local_device(path: &Path, key: &[u8], user_id: &str, device_id: &str) {
        let db = DbHandle::open(Some(&path.to_string_lossy()), key, None).unwrap();
        let user_id = user_id.to_owned();
        let device_id = device_id.to_owned();
        db.write_tx(move |ctx| {
            let identity = IdentityKeyPair::generate(&mut rand::rng());
            SignalStore::install_identity(ctx.conn, &identity, 1)?;
            device_store::store_local(
                ctx.conn,
                &user_id,
                &LocalDevice {
                    device_id: device_id.clone(),
                    primary_device_id: device_id,
                },
            )
        })
        .await
        .unwrap();
        db.shutdown().await;
    }

    #[tokio::test]
    async fn restore_from_session_storage_notifies_only_after_restore_completes() {
        let dir = TempDir::new().unwrap();
        let host = TestStorageHost::new(dir.path().to_path_buf());
        let key = vec![0x42; 32];
        host.set_key("alice", key.clone());
        seed_local_device(
            &host.db_path_for("alice"),
            &key,
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
        )
        .await;

        let now_ms = 1_000_000;
        let session = sample_session("Alice", now_ms + 3_600_000);
        let storage = MemorySessionStorage::new(Some(session));
        let listener = RecordingListener::new();
        let mgr = make_manager(
            &dir,
            Arc::clone(&host),
            storage,
            MockTransport::new(),
            Arc::clone(&listener),
            now_ms,
        );

        mgr.start_restore();
        mgr.wait_for_restore().await;

        let client = mgr.ready_client().await.expect("restored client");
        assert_eq!(client.auth_state(), AuthState::Authenticated);
        assert_eq!(client.username().as_deref(), Some("Alice"));
        // Listener saw the client only AFTER restore_persisted_session() authenticated it.
        assert_eq!(listener.snapshot(), vec![Some(AuthState::Authenticated)]);
        assert_eq!(host.opened_paths.lock().unwrap().len(), 1);

        mgr.discard_client().await;
    }

    async fn entry_count(path: &Path, key: &[u8]) -> i64 {
        let db = DbHandle::open(Some(&path.to_string_lossy()), key, None).unwrap();
        let count = db
            .read(|conn| Ok(conn.query_row("SELECT count(*) FROM entries", [], |r| r.get(0))?))
            .await
            .unwrap();
        db.shutdown().await;
        count
    }

    #[tokio::test]
    async fn starting_the_app_erases_what_expired_in_every_account() {
        let dir = TempDir::new().unwrap();
        let host = TestStorageHost::new(dir.path().to_path_buf());
        let key = vec![0x42; 32];
        for (account, digit) in [("alice", "1"), ("bob", "2")] {
            host.set_key(account, key.clone());
            let path = host.db_path_for(account);
            let device_id = format!("{digit}2222222-2222-4222-8222-222222222222");
            let user_id = format!("{digit}1111111-1111-4111-8111-111111111111");
            seed_local_device(&path, &key, &user_id, &device_id).await;
            let db = DbHandle::open(Some(&path.to_string_lossy()), &key, None).unwrap();
            db.write_tx(move |ctx| {
                let entry = Entry {
                    wire_id: "story".to_owned(),
                    author_user_id: user_id,
                    sent_at: 1,
                    body: EntryBody::Story {
                        content: "x".to_owned(),
                        attachment: None,
                        caption_meta: None,
                    },
                };
                content_store::insert_entry(ctx.conn, &entry)
            })
            .await
            .unwrap();
            db.shutdown().await;
            assert_eq!(entry_count(&path, &key).await, 1);
        }

        let now_ms = 2 * MAX_EPHEMERAL_AGE_MS;
        let mgr = make_manager(
            &dir,
            Arc::clone(&host),
            MemorySessionStorage::new(Some(sample_session("Alice", now_ms + 3_600_000))),
            MockTransport::new(),
            RecordingListener::new(),
            now_ms,
        );
        mgr.start_restore();
        mgr.wait_for_restore().await;
        // Held until the signed-out accounts have been swept.
        drop(mgr.inner.lifecycle_mutex.lock().await);
        assert_eq!(entry_count(&host.db_path_for("bob"), &key).await, 0);
        // Suspending sweeps the live one, should its own job not have run yet.
        mgr.suspend_client().await;
        assert_eq!(entry_count(&host.db_path_for("alice"), &key).await, 0);
    }

    #[tokio::test]
    async fn database_undecryptable_recovers_by_discarding_storage_clearing_session_and_purging_cache()
     {
        let dir = TempDir::new().unwrap();
        let host = TestStorageHost::new(dir.path().to_path_buf());
        let cache_dir = dir.path().join("attachments");
        fs::create_dir_all(&cache_dir).unwrap();
        let cached_file = cache_dir.join("stale.jpg");
        fs::write(&cached_file, b"stale-bytes").unwrap();

        // Create a real DB encrypted with key A, then configure the host to supply key B so SQLCipher
        // returns DatabaseUndecryptable on first open.
        let db_path = host.db_path_for("alice");
        seed_local_device(
            &db_path,
            &[0x11; 32],
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
        )
        .await;
        host.set_key("alice", vec![0x99; 32]);

        let storage = MemorySessionStorage::new(Some(sample_session("alice", 2_000_000)));
        let listener = RecordingListener::new();
        let mgr = make_manager(
            &dir,
            Arc::clone(&host),
            Arc::clone(&storage),
            MockTransport::new(),
            Arc::clone(&listener),
            1_000_000,
        );

        let client = mgr
            .replace_client("Alice".to_owned())
            .await
            .expect("recovered cleanly");
        assert_eq!(client.auth_state(), AuthState::LoggedOut);
        assert_eq!(host.discard_count.load(Ordering::SeqCst), 1);
        assert_eq!(storage.clear_count.load(Ordering::SeqCst), 1);
        assert!(storage.load().unwrap().is_none());
        assert!(!cached_file.exists(), "attachment cache should be purged");
        assert_eq!(host.opened_paths.lock().unwrap().len(), 1);

        // Also verify DatabaseUndecryptable returned directly from database_key() triggers recovery.
        let clears_before = storage.clear_count.load(Ordering::SeqCst);
        host.fail_key_undecryptable.store(1, Ordering::SeqCst);
        let _ = mgr
            .replace_client("bob".to_owned())
            .await
            .expect("recovered from missing key");
        assert_eq!(host.discard_count.load(Ordering::SeqCst), 2);
        assert!(storage.clear_count.load(Ordering::SeqCst) > clears_before);

        mgr.discard_client().await;
    }

    #[tokio::test]
    async fn reuse_or_replace_reuses_logged_out_same_account_and_replaces_different_account() {
        let dir = TempDir::new().unwrap();
        let host = TestStorageHost::new(dir.path().to_path_buf());
        let storage = MemorySessionStorage::new(None);
        let listener = RecordingListener::new();
        let mgr = make_manager(
            &dir,
            host,
            storage,
            MockTransport::new(),
            Arc::clone(&listener),
            1_000_000,
        );

        let first = mgr.replace_client("Alice".to_owned()).await.unwrap();
        let reused = mgr
            .reuse_or_replace_client("alice".to_owned())
            .await
            .unwrap();
        assert!(
            Arc::ptr_eq(&first, &reused),
            "same-account logged-out client should be reused"
        );
        assert_eq!(
            listener.snapshot().len(),
            1,
            "reuse should not emit a replacement event"
        );

        let replaced = mgr.reuse_or_replace_client("bob".to_owned()).await.unwrap();
        assert!(
            !Arc::ptr_eq(&first, &replaced),
            "different account should open a new client"
        );
        assert_eq!(listener.snapshot().len(), 2);

        mgr.discard_client().await;
    }

    #[tokio::test]
    async fn replace_client_cancels_in_flight_restore_without_racing() {
        let dir = TempDir::new().unwrap();
        let host = TestStorageHost::new(dir.path().to_path_buf());
        let key = vec![0x42; 32];
        host.set_key("alice", key.clone());
        seed_local_device(
            &host.db_path_for("alice"),
            &key,
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
        )
        .await;

        // Expired token forces restore_persisted_session() to hit the transport (which blocks).
        // `expires_at` is Unix seconds while `clock` returns Unix milliseconds.
        let now_ms = 1_000_000_000;
        let expired = sample_session("alice", (now_ms / 1000) - 60);
        let storage = MemorySessionStorage::new(Some(expired));
        let (transport, http_started, _http_release) = MockTransport::blocking();
        let listener = RecordingListener::new();
        let mgr = make_manager(
            &dir,
            host,
            storage,
            transport,
            Arc::clone(&listener),
            now_ms,
        );

        mgr.start_restore();
        http_started.notified().await;

        // While restore is suspended in token refresh, replace_client must cancel it cleanly
        // without blocking on the stuck HTTP request or letting restore overwrite bob's client.
        let bob = mgr.replace_client("bob".to_owned()).await.unwrap();
        let current = mgr.current_client().expect("bob should be active");
        assert!(Arc::ptr_eq(&bob, &current));
        // Restore was cancelled before completion, so the listener only ever saw bob.
        assert_eq!(listener.snapshot(), vec![Some(AuthState::LoggedOut)]);

        mgr.discard_client().await;
    }

    #[tokio::test]
    async fn suspend_client_closes_db_without_notifying_logged_out_and_reopens_on_foreground() {
        let dir = TempDir::new().unwrap();
        let host = TestStorageHost::new(dir.path().to_path_buf());
        let key = vec![0x42; 32];
        host.set_key("alice", key.clone());
        let db_path = host.db_path_for("alice");
        seed_local_device(
            &db_path,
            &key,
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
        )
        .await;

        let now_ms = 1_000_000;
        let session = sample_session("Alice", now_ms + 3_600_000);
        let storage = MemorySessionStorage::new(Some(session));
        let listener = RecordingListener::new();
        let mgr = make_manager(
            &dir,
            Arc::clone(&host),
            storage,
            MockTransport::new(),
            Arc::clone(&listener),
            now_ms,
        );

        mgr.app_foregrounded();
        mgr.start_restore();
        let initial = mgr.ready_client().await.expect("initial restored client");
        assert_eq!(initial.auth_state(), AuthState::Authenticated);
        assert_eq!(listener.snapshot(), vec![Some(AuthState::Authenticated)]);
        assert!(
            DbHandle::open(Some(&db_path.to_string_lossy()), &key, None).is_err(),
            "DB path should be locked while client is active"
        );

        // If the app is already foregrounded when suspend_client runs, it must no-op.
        mgr.suspend_client().await;
        let still_active = mgr
            .current_client()
            .expect("client should remain active while foregrounded");
        assert!(Arc::ptr_eq(&initial, &still_active));
        assert!(
            DbHandle::open(Some(&db_path.to_string_lossy()), &key, None).is_err(),
            "DB path should remain locked when suspend_client no-ops"
        );

        // Backgrounding + suspend_client closes the DB without notifying loggedOut.
        mgr.app_backgrounded();
        mgr.suspend_client().await;
        assert!(
            mgr.current_client().is_none(),
            "current_client should be cleared on suspend"
        );
        assert_eq!(
            listener.snapshot(),
            vec![Some(AuthState::Authenticated)],
            "suspend_client must not notify on_client_replaced(None)"
        );
        let probe_db = DbHandle::open(Some(&db_path.to_string_lossy()), &key, None)
            .expect("DB path lock should be released after suspend_client");
        probe_db.shutdown().await;

        // Foregrounding again reopens the persisted session cleanly.
        mgr.app_foregrounded();
        mgr.start_restore();
        let reopened = mgr
            .ready_client()
            .await
            .expect("client should reopen on foreground");
        assert!(!Arc::ptr_eq(&initial, &reopened));
        assert_eq!(reopened.auth_state(), AuthState::Authenticated);
        assert_eq!(reopened.username().as_deref(), Some("Alice"));
        assert_eq!(
            listener.snapshot(),
            vec![
                Some(AuthState::Authenticated),
                Some(AuthState::Authenticated)
            ]
        );
        assert_eq!(host.opened_paths.lock().unwrap().len(), 2);

        mgr.discard_client().await;
    }

    #[tokio::test]
    async fn suspend_client_notifies_none_for_logged_out_and_when_session_cleared_in_background() {
        let dir = TempDir::new().unwrap();
        let host = TestStorageHost::new(dir.path().to_path_buf());
        let key = vec![0x42; 32];
        host.set_key("alice", key.clone());
        seed_local_device(
            &host.db_path_for("alice"),
            &key,
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
        )
        .await;

        let now_ms = 1_000_000;
        let storage = MemorySessionStorage::new(None);
        let listener = RecordingListener::new();
        let mgr = make_manager(
            &dir,
            Arc::clone(&host),
            Arc::clone(&storage),
            MockTransport::new(),
            Arc::clone(&listener),
            now_ms,
        );

        // 1) Suspending a LoggedOut client notifies on_client_replaced(None) immediately.
        mgr.app_foregrounded();
        let logged_out = mgr.replace_client("bob".to_owned()).await.unwrap();
        assert_eq!(logged_out.auth_state(), AuthState::LoggedOut);
        assert_eq!(listener.snapshot(), vec![Some(AuthState::LoggedOut)]);

        mgr.app_backgrounded();
        mgr.suspend_client().await;
        assert!(mgr.current_client().is_none());
        assert_eq!(
            listener.snapshot(),
            vec![Some(AuthState::LoggedOut), None],
            "suspending a LoggedOut client must notify on_client_replaced(None)"
        );

        // 2) Suspending an Authenticated client, clearing SessionStorage while backgrounded, and
        //    foregrounding + start_restore() notifies on_client_replaced(None).
        storage
            .save(sample_session("Alice", now_ms + 3_600_000))
            .unwrap();
        mgr.app_foregrounded();
        mgr.start_restore();
        let authed = mgr.ready_client().await.expect("restored client");
        assert_eq!(authed.auth_state(), AuthState::Authenticated);
        assert_eq!(
            listener.snapshot(),
            vec![
                Some(AuthState::LoggedOut),
                None,
                Some(AuthState::Authenticated),
            ]
        );

        mgr.app_backgrounded();
        mgr.suspend_client().await;
        assert!(mgr.current_client().is_none());
        assert_eq!(
            listener.snapshot(),
            vec![
                Some(AuthState::LoggedOut),
                None,
                Some(AuthState::Authenticated),
            ],
            "suspending an Authenticated client must not notify None yet"
        );

        // Simulate the NSE invalidating the persisted session while backgrounded.
        storage.clear().unwrap();
        mgr.app_foregrounded();
        mgr.start_restore();
        mgr.wait_for_restore().await;
        assert!(mgr.current_client().is_none());
        assert_eq!(
            listener.snapshot(),
            vec![
                Some(AuthState::LoggedOut),
                None,
                Some(AuthState::Authenticated),
                None,
            ],
            "failed restore after authenticated suspend must notify on_client_replaced(None)"
        );
    }

    #[tokio::test]
    async fn discard_client_shuts_down_clears_client_and_notifies_none() {
        let dir = TempDir::new().unwrap();
        let host = TestStorageHost::new(dir.path().to_path_buf());
        let key = vec![0x42; 32];
        host.set_key("alice", key.clone());
        let db_path = host.db_path_for("alice");
        let storage = MemorySessionStorage::new(None);
        let listener = RecordingListener::new();
        let mgr = make_manager(
            &dir,
            Arc::clone(&host),
            storage,
            MockTransport::new(),
            Arc::clone(&listener),
            1_000_000,
        );

        let _client = mgr.replace_client("alice".to_owned()).await.unwrap();
        assert!(mgr.current_client().is_some());
        assert!(
            DbHandle::open(Some(&db_path.to_string_lossy()), &key, None).is_err(),
            "DB path should be locked while client is active"
        );

        mgr.discard_client().await;
        assert!(mgr.current_client().is_none());
        assert_eq!(listener.snapshot(), vec![Some(AuthState::LoggedOut), None]);
        let probe_db = DbHandle::open(Some(&db_path.to_string_lossy()), &key, None)
            .expect("DB path lock should be released after discard_client");
        probe_db.shutdown().await;
    }

    #[tokio::test]
    async fn drain_for_push_returns_none_without_session_and_drains_when_session_exists() {
        let dir = TempDir::new().unwrap();
        let host = TestStorageHost::new(dir.path().to_path_buf());
        let key = vec![0x42; 32];
        host.set_key("alice", key.clone());
        seed_local_device(
            &host.db_path_for("alice"),
            &key,
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
        )
        .await;

        let now_ms = 1_000_000;
        let storage = MemorySessionStorage::new(None);
        let listener = RecordingListener::new();
        let mgr = make_manager(
            &dir,
            Arc::clone(&host),
            Arc::clone(&storage),
            MockTransport::new(),
            Arc::clone(&listener),
            now_ms,
        );

        assert_eq!(mgr.drain_for_push(50).await, None);
        assert!(mgr.current_client().is_none());

        storage
            .save(sample_session("Alice", now_ms + 3_600_000))
            .unwrap();
        let outcome = mgr
            .drain_for_push(50)
            .await
            .expect("drain should restore and return an outcome");
        assert_eq!(
            outcome,
            PushDrainOutcome {
                processed: 0,
                notice: None,
            }
        );
        assert!(mgr.current_client().is_some());
        assert_eq!(listener.snapshot(), vec![Some(AuthState::Authenticated)]);

        mgr.discard_client().await;
    }

    #[tokio::test]
    async fn start_restore_noops_while_in_flight_and_reopens_after_completion_and_suspend() {
        let dir = TempDir::new().unwrap();
        let host = TestStorageHost::new(dir.path().to_path_buf());
        let key = vec![0x42; 32];
        host.set_key("alice", key.clone());
        seed_local_device(
            &host.db_path_for("alice"),
            &key,
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
        )
        .await;

        // 1) Calling start_restore() while a restore is already in flight is a no-op.
        let now_ms = 1_000_000_000;
        let expired = sample_session("alice", (now_ms / 1000) - 60);
        let blocking_storage = MemorySessionStorage::new(Some(expired));
        let (blocking_transport, http_started, http_release) = MockTransport::blocking();
        let blocking_mgr = make_manager(
            &dir,
            Arc::clone(&host),
            blocking_storage,
            Arc::clone(&blocking_transport) as Arc<dyn Transport>,
            RecordingListener::new(),
            now_ms,
        );

        blocking_mgr.start_restore();
        http_started.notified().await;
        blocking_mgr.start_restore();
        assert_eq!(blocking_transport.http_calls.load(Ordering::SeqCst), 1);
        assert_eq!(host.opened_paths.lock().unwrap().len(), 1);
        http_release.notify_one();
        blocking_mgr.wait_for_restore().await;
        blocking_mgr.discard_client().await;

        // 2) Calling start_restore() again after a completed restore (RestoreDoneGuard) and
        //    after suspend_client() reopens the session.
        let storage = MemorySessionStorage::new(None);
        let listener = RecordingListener::new();
        let mgr = make_manager(
            &dir,
            Arc::clone(&host),
            Arc::clone(&storage),
            MockTransport::new(),
            Arc::clone(&listener),
            now_ms,
        );

        mgr.start_restore();
        mgr.wait_for_restore().await;
        assert!(mgr.current_client().is_none());

        storage
            .save(sample_session("Alice", (now_ms / 1000) + 3_600))
            .unwrap();
        mgr.start_restore();
        let first = mgr
            .ready_client()
            .await
            .expect("second start_restore after completed restore should open session");
        assert_eq!(first.auth_state(), AuthState::Authenticated);

        mgr.app_backgrounded();
        mgr.suspend_client().await;
        assert!(mgr.current_client().is_none());

        mgr.app_foregrounded();
        mgr.start_restore();
        let reopened = mgr
            .ready_client()
            .await
            .expect("start_restore after suspend_client should reopen session");
        assert!(!Arc::ptr_eq(&first, &reopened));
        assert_eq!(reopened.auth_state(), AuthState::Authenticated);

        mgr.discard_client().await;
    }

    #[tokio::test]
    async fn replace_client_notifies_none_when_open_fails_after_authenticated_suspend() {
        let dir = TempDir::new().unwrap();
        let host = TestStorageHost::new(dir.path().to_path_buf());
        let key = vec![0x42; 32];
        host.set_key("alice", key.clone());
        seed_local_device(
            &host.db_path_for("alice"),
            &key,
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
        )
        .await;

        let now_ms = 1_000_000;
        let storage = MemorySessionStorage::new(Some(sample_session("Alice", now_ms + 3_600_000)));
        let listener = RecordingListener::new();
        let mgr = make_manager(
            &dir,
            Arc::clone(&host),
            storage,
            MockTransport::new(),
            Arc::clone(&listener),
            now_ms,
        );

        mgr.app_foregrounded();
        mgr.start_restore();
        let authed = mgr.ready_client().await.expect("restored client");
        assert_eq!(authed.auth_state(), AuthState::Authenticated);

        mgr.app_backgrounded();
        mgr.suspend_client().await;
        assert!(mgr.current_client().is_none());
        assert_eq!(listener.snapshot(), vec![Some(AuthState::Authenticated)]);

        host.fail_key_storage_error.store(true, Ordering::SeqCst);
        assert!(matches!(
            mgr.replace_client("bob".to_owned()).await,
            Err(ObscuraError::StorageFailed { .. })
        ));
        assert_eq!(
            listener.snapshot(),
            vec![Some(AuthState::Authenticated), None]
        );
    }

    #[tokio::test]
    async fn forward_presence_propagates_foreground_state_to_newly_opened_client() {
        let dir = TempDir::new().unwrap();
        let host = TestStorageHost::new(dir.path().to_path_buf());
        let key = vec![0x42; 32];
        host.set_key("alice", key.clone());
        seed_local_device(
            &host.db_path_for("alice"),
            &key,
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
        )
        .await;

        let now_ms = 1_000_000;
        let storage = MemorySessionStorage::new(Some(sample_session("Alice", now_ms + 3_600_000)));

        // Backgrounded manager keeps restored client disconnected.
        let bg_transport = MockTransport::new();
        let bg_mgr = make_manager(
            &dir,
            Arc::clone(&host),
            Arc::clone(&storage),
            Arc::clone(&bg_transport) as Arc<dyn Transport>,
            RecordingListener::new(),
            now_ms,
        );
        bg_mgr.start_restore();
        let bg_client = bg_mgr.ready_client().await.expect("backgrounded client");
        assert_eq!(bg_client.auth_state(), AuthState::Authenticated);
        assert_eq!(bg_client.connection_state(), ConnectionState::Disconnected);
        assert_eq!(bg_transport.ws_opens.load(Ordering::SeqCst), 0);
        bg_mgr.discard_client().await;

        // Foregrounded manager connects the restored client.
        let fg_transport = MockTransport::new();
        let fg_mgr = make_manager(
            &dir,
            Arc::clone(&host),
            storage,
            Arc::clone(&fg_transport) as Arc<dyn Transport>,
            RecordingListener::new(),
            now_ms,
        );
        fg_mgr.app_foregrounded();
        fg_mgr.start_restore();
        let fg_client = fg_mgr.ready_client().await.expect("foregrounded client");
        assert_eq!(fg_client.auth_state(), AuthState::Authenticated);
        assert_eq!(fg_client.connection_state(), ConnectionState::Connected);
        assert!(fg_transport.ws_opens.load(Ordering::SeqCst) >= 1);
        fg_mgr.discard_client().await;
    }

    const NOW_MS: i64 = 1_000_000_000;
    const SIGNED_IN: Option<AuthState> = Some(AuthState::Authenticated);

    /// A backgrounded manager for alice, whose persisted session is valid.
    struct Alice {
        _dir: TempDir,
        host: Arc<TestStorageHost>,
        storage: Arc<MemorySessionStorage>,
        listener: Arc<RecordingListener>,
        mgr: Arc<SessionManager>,
    }

    impl Alice {
        async fn new(transport: Arc<dyn Transport>) -> Self {
            let dir = TempDir::new().unwrap();
            let host = TestStorageHost::new(dir.path().to_path_buf());
            let key = vec![0x42; 32];
            host.set_key("alice", key.clone());
            let session = sample_session("alice", NOW_MS / 1000 + 3_600);
            seed_local_device(
                &host.db_path_for("alice"),
                &key,
                &session.user_id,
                &session.device_id,
            )
            .await;
            let storage = MemorySessionStorage::new(Some(session));
            let listener = RecordingListener::new();
            let mgr = make_manager(
                &dir,
                Arc::clone(&host),
                Arc::clone(&storage),
                transport,
                Arc::clone(&listener),
                NOW_MS,
            );
            Self {
                _dir: dir,
                host,
                storage,
                listener,
                mgr,
            }
        }

        async fn suspended(transport: Arc<dyn Transport>) -> Self {
            let alice = Self::new(transport).await;
            alice.restore().await;
            alice.mgr.suspend_client().await;
            assert!(alice.mgr.current_client().is_none());
            assert_eq!(alice.listener.snapshot(), vec![SIGNED_IN]);
            alice
        }

        async fn restore(&self) {
            self.mgr.start_restore();
            self.mgr.wait_for_restore().await;
        }

        /// Needs a blocking transport, as the restore then waits for a token refresh.
        async fn start_stuck_restore(&self) {
            self.storage
                .save(sample_session("alice", NOW_MS / 1000 - 60))
                .unwrap();
            self.mgr.start_restore();
            tokio::time::timeout(Duration::from_secs(10), async {
                while self.mgr.current_client().is_none() {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .expect("restore should open the client");
        }
    }

    #[tokio::test]
    async fn cancelled_restore_leaves_no_client_and_does_not_forget_a_suspend() {
        let alice = Alice::new(MockTransport::blocking().0).await;
        alice.start_stuck_restore().await;
        alice.mgr.suspend_client().await;
        assert!(alice.mgr.current_client().is_none());
        alice.storage.clear().unwrap();
        alice.restore().await;
        assert_eq!(alice.listener.snapshot(), vec![]);

        let alice = Alice::suspended(MockTransport::blocking().0).await;
        alice.start_stuck_restore().await;
        alice.mgr.suspend_client().await;
        assert!(alice.mgr.current_client().is_none());
        assert_eq!(alice.listener.snapshot(), vec![SIGNED_IN]);
        alice.storage.clear().unwrap();
        alice.restore().await;
        assert_eq!(alice.listener.snapshot(), vec![SIGNED_IN, None]);
    }

    #[tokio::test]
    async fn discard_during_a_restore_notifies_none_once() {
        let alice = Alice::suspended(MockTransport::blocking().0).await;
        alice.start_stuck_restore().await;
        alice.mgr.discard_client().await;
        assert!(alice.mgr.current_client().is_none());
        assert_eq!(alice.listener.snapshot(), vec![SIGNED_IN, None]);

        alice.storage.clear().unwrap();
        alice.restore().await;
        assert_eq!(alice.listener.snapshot(), vec![SIGNED_IN, None]);
    }

    #[tokio::test]
    async fn restore_that_cannot_reopen_a_suspended_client_notifies_none_once() {
        let alice = Alice::suspended(MockTransport::new()).await;
        // Suspending again changes nothing.
        alice.mgr.suspend_client().await;
        assert_eq!(alice.listener.snapshot(), vec![SIGNED_IN]);

        alice
            .host
            .fail_key_storage_error
            .store(true, Ordering::SeqCst);
        alice.restore().await;
        assert!(alice.mgr.current_client().is_none());
        assert_eq!(alice.listener.snapshot(), vec![SIGNED_IN, None]);
        alice.restore().await;
        assert_eq!(alice.listener.snapshot(), vec![SIGNED_IN, None]);
    }

    #[tokio::test]
    async fn push_after_a_suspend_notifies_none_when_the_session_is_gone() {
        let alice = Alice::suspended(MockTransport::new()).await;
        alice.storage.clear().unwrap();
        assert_eq!(alice.mgr.drain_for_push(50).await, None);
        assert_eq!(alice.listener.snapshot(), vec![SIGNED_IN, None]);
    }

    #[tokio::test]
    async fn failed_replace_notifies_none_only_if_there_was_a_client() {
        let alice = Alice::new(MockTransport::new()).await;
        alice.restore().await;
        alice
            .host
            .fail_key_storage_error
            .store(true, Ordering::SeqCst);
        for _ in 0..2 {
            assert!(alice.mgr.replace_client("bob".to_owned()).await.is_err());
            assert!(alice.mgr.current_client().is_none());
            assert_eq!(alice.listener.snapshot(), vec![SIGNED_IN, None]);
        }
    }

    #[tokio::test]
    async fn replace_whose_logout_fails_closes_the_client_and_notifies_none() {
        let alice = Alice::new(MockTransport::new()).await;
        alice.restore().await;
        alice.storage.fail_clear.store(true, Ordering::SeqCst);
        assert!(alice.mgr.replace_client("bob".to_owned()).await.is_err());
        assert!(alice.mgr.current_client().is_none());
        assert_eq!(alice.listener.snapshot(), vec![SIGNED_IN, None]);
    }
}
