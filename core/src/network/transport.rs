use std::collections::HashMap;
use std::sync::{Arc, Weak};

use serde::{Deserialize, Serialize};

use crate::error::ObscuraError;
use crate::network::gateway::GatewayInner;
use crate::types::{AuthState, ConnectionState, ContentKind};

#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedSession {
    pub token: String,
    pub refresh_token: String,
    pub expires_at: i64,
    pub user_id: String,
    pub device_id: String,
    pub username: String,
}

#[uniffi::export(with_foreign)]
pub trait SessionStorage: Send + Sync {
    fn save(&self, session: PersistedSession) -> Result<(), ObscuraError>;
    fn load(&self) -> Result<Option<PersistedSession>, ObscuraError>;
    fn clear(&self) -> Result<(), ObscuraError>;
}

/// Diagnostics for the host's system log. Nothing here names a user, device,
/// envelope or attachment: hosts only log these, and an id in logcat or the
/// iOS system log links accounts to each other. Every string passes through
/// [`crate::redact::RedactingLogger`] first.
#[uniffi::export(with_foreign)]
pub trait ObscuraLogger: Send + Sync {
    fn log(&self, message: String);
    fn decrypt_failed(&self, reason: String);
    fn ack_failed(&self, reason: String);
    fn token_refresh_failed(&self, attempt: i32, reason: String);
    fn pre_key_sync_failed(&self, reason: String);
    fn identity_changed(&self);
    fn session_establish_failed(&self, reason: String);
    fn database_error(&self, store: String, operation: String, reason: String);
}

#[uniffi::export(with_foreign)]
pub trait ClientEventListener: Send + Sync {
    fn on_connection_state_changed(&self, state: ConnectionState);
    fn on_auth_state_changed(&self, state: AuthState);
    fn on_friends_changed(&self);
    /// A user's identity key changed; re-read friends for their `identity`. Content-free, like
    /// `on_friends_changed`, so the event carries nothing a host could log.
    fn on_identity_changed(&self);
    fn on_friend_request_received(&self);
    fn on_content_received(&self, kind: ContentKind);
    /// The `delivery` of an entry changed; re-read entries of `kind`.
    fn on_delivery_changed(&self, kind: ContentKind);
    /// Entries of `kind`, or a profile, were erased; re-read them.
    fn on_content_erased(&self, kind: ContentKind);
    fn on_peer_typing_changed(&self, peer_user_id: String, is_typing: bool);
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: HashMap<String, String>,
    pub body: Option<Vec<u8>>,
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
    pub retry_after: Option<String>,
}

/// Handle to an open or opening WebSocket managed by the host platform's [`Transport`].
#[uniffi::export(with_foreign)]
pub trait WebSocketHandle: Send + Sync {
    fn send(&self, bytes: Vec<u8>) -> Result<(), ObscuraError>;

    /// Closes the underlying socket and releases per-socket resources (tasks, timers, sessions).
    ///
    /// Implementations must be idempotent and should suppress subsequent [`WebSocketSink`]
    /// callbacks (including `on_closed`) once client-initiated close has begun. [`Gateway`] also
    /// guards every sink callback with a generation counter so any racing late callback is ignored
    /// and never triggers a spurious reconnect.
    fn close_socket(&self);
}

/// Platform HTTP and WebSocket transport implemented by the Android (`OkHttpTransport`) and iOS
/// (`UrlSessionTransport`) hosts.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait Transport: Send + Sync {
    /// Executes an HTTP request.
    ///
    /// Implementations should enforce per-operation inactivity timeouts (15s) rather than a short
    /// total-transfer deadline so large attachment uploads and downloads succeed on slow networks
    /// while bytes are actively flowing.
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ObscuraError>;

    /// Opens a WebSocket to `url`, delivering lifecycle and frame events to `sink`.
    ///
    /// `sink.on_closed` should be invoked at most once on unexpected closure (server close or
    /// transport error) and suppressed after client-initiated [`WebSocketHandle::close_socket`].
    fn open_websocket(
        &self,
        url: String,
        sink: Arc<WebSocketSink>,
    ) -> Result<Arc<dyn WebSocketHandle>, ObscuraError>;
}

#[derive(uniffi::Object)]
pub struct WebSocketSink {
    pub(crate) gateway: Weak<GatewayInner>,
    pub(crate) generation: u64,
}

impl WebSocketSink {
    pub(crate) fn new(gateway: Weak<GatewayInner>, generation: u64) -> Self {
        Self {
            gateway,
            generation,
        }
    }
}

#[uniffi::export]
impl WebSocketSink {
    pub fn on_open(&self) {
        if let Some(gw) = self.gateway.upgrade() {
            gw.on_open(self.generation);
        }
    }

    pub fn on_binary(&self, bytes: Vec<u8>) {
        if let Some(gw) = self.gateway.upgrade() {
            gw.on_binary(self.generation, bytes);
        }
    }

    pub fn on_text(&self, text: String) {
        if let Some(gw) = self.gateway.upgrade() {
            gw.on_text(self.generation, text);
        }
    }

    pub fn on_closed(&self, reason: String) {
        if let Some(gw) = self.gateway.upgrade() {
            gw.on_closed(self.generation, reason);
        }
    }
}
