#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use obscura_core::crypto::prekeys::{
    DeviceKeysJson, KyberPreKeyJson, OneTimePreKeyJson, PreKeyCounts, PreKeyUploadJson,
    SignedPreKeyJson,
};
use obscura_core::error::ObscuraError;
use obscura_core::network::transport::{
    ClientEventListener, HttpRequest, HttpResponse, ObscuraLogger, PersistedSession,
    SessionStorage, Transport, WebSocketHandle, WebSocketSink,
};
use obscura_core::proto::server::{
    Envelope, EnvelopeBatch, SendMessageRequest, SendMessageResponse, WebSocketFrame,
    send_message_response, web_socket_frame,
};
use obscura_core::types::{
    AuthState, ConnectionState, ContentKind, FriendStatus, ObscuraClientConfig, PushPlatform,
};
use obscura_core::wire::uuid_codec::{uuid_string, uuid_to_bytes};
use obscura_core::{ObscuraClient, link_code_device_name};
use prost::Message as _;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Default)]
pub struct MemorySessionStorage {
    pub data: Mutex<Option<PersistedSession>>,
}

impl SessionStorage for MemorySessionStorage {
    fn save(&self, session: PersistedSession) -> Result<(), ObscuraError> {
        *self.data.lock().unwrap() = Some(session);
        Ok(())
    }

    fn load(&self) -> Result<Option<PersistedSession>, ObscuraError> {
        Ok(self.data.lock().unwrap().clone())
    }

    fn clear(&self) -> Result<(), ObscuraError> {
        *self.data.lock().unwrap() = None;
        Ok(())
    }
}

/// Records every string the core hands the host, whichever method carries it.
#[derive(Default)]
pub struct TestLogger {
    pub lines: Mutex<Vec<String>>,
    pub identity_changes: Mutex<u32>,
    pub decrypt_failures: Mutex<Vec<String>>,
    pub ack_failures: Mutex<Vec<String>>,
    pub token_refresh_failures: Mutex<Vec<(i32, String)>>,
}

impl TestLogger {
    fn line(&self, line: String) {
        self.lines.lock().unwrap().push(line);
    }
}

impl ObscuraLogger for TestLogger {
    fn log(&self, message: String) {
        self.line(message);
    }
    fn decrypt_failed(&self, reason: String) {
        self.line(format!("decrypt failed: {reason}"));
        self.decrypt_failures.lock().unwrap().push(reason);
    }
    fn ack_failed(&self, reason: String) {
        self.line(format!("ack failed: {reason}"));
        self.ack_failures.lock().unwrap().push(reason);
    }
    fn token_refresh_failed(&self, attempt: i32, reason: String) {
        self.line(format!("token refresh failed ({attempt}): {reason}"));
        self.token_refresh_failures
            .lock()
            .unwrap()
            .push((attempt, reason));
    }
    fn pre_key_sync_failed(&self, reason: String) {
        self.line(format!("prekey sync failed: {reason}"));
    }
    fn identity_changed(&self) {
        *self.identity_changes.lock().unwrap() += 1;
    }
    fn session_establish_failed(&self, reason: String) {
        self.line(format!("session establish failed: {reason}"));
    }
    fn database_error(&self, store: String, operation: String, reason: String) {
        self.line(format!("db error {store}.{operation}: {reason}"));
    }
}

#[derive(Default)]
pub struct TestListener {
    pub auth_states: Mutex<Vec<AuthState>>,
    pub conn_states: Mutex<Vec<ConnectionState>>,
    pub friends_changes: Mutex<u32>,
    pub identity_changes: Mutex<u32>,
    pub friend_requests_received: Mutex<u32>,
    pub kinds_received: Mutex<Vec<ContentKind>>,
    pub delivery_changes: Mutex<Vec<ContentKind>>,
    pub kinds_erased: Mutex<Vec<ContentKind>>,
    pub typing_events: Mutex<Vec<(String, bool)>>,
}

impl ClientEventListener for TestListener {
    fn on_connection_state_changed(&self, state: ConnectionState) {
        self.conn_states.lock().unwrap().push(state);
    }
    fn on_auth_state_changed(&self, state: AuthState) {
        self.auth_states.lock().unwrap().push(state);
    }
    fn on_friends_changed(&self) {
        *self.friends_changes.lock().unwrap() += 1;
    }
    fn on_identity_changed(&self) {
        *self.identity_changes.lock().unwrap() += 1;
    }
    fn on_friend_request_received(&self) {
        *self.friend_requests_received.lock().unwrap() += 1;
    }
    fn on_content_received(&self, kind: ContentKind) {
        self.kinds_received.lock().unwrap().push(kind);
    }
    fn on_delivery_changed(&self, kind: ContentKind) {
        self.delivery_changes.lock().unwrap().push(kind);
    }
    fn on_content_erased(&self, kind: ContentKind) {
        self.kinds_erased.lock().unwrap().push(kind);
    }
    fn on_peer_typing_changed(&self, peer_user_id: String, is_typing: bool) {
        self.typing_events
            .lock()
            .unwrap()
            .push((peer_user_id, is_typing));
    }
}

pub struct ServerAccount {
    pub user_id: String,
    pub password: String,
    pub identity_key: String,
}

pub struct ServerDevice {
    pub device_id: String,
    pub user_id: String,
    pub name: String,
    pub is_primary: bool,
    pub registration_id: u32,
    pub identity_key: String,
    pub signed_pre_key: SignedPreKeyJson,
    pub last_resort_kyber_pre_key: KyberPreKeyJson,
    pub one_time_pre_keys: VecDeque<OneTimePreKeyJson>,
    pub kyber_pre_keys: VecDeque<KyberPreKeyJson>,
    pub token: String,
    pub refresh_token: String,
    pub expires_at: i64,
    pub mailbox: Vec<Envelope>,
    pub ws_sink: Option<Arc<WebSocketSink>>,
}

pub struct ServerLinkSession {
    pub user_id: String,
    pub approved_envelope: Option<Vec<u8>>,
}

pub struct RecordedSendRequest {
    pub sender_user_id: String,
    pub recipient_user_ids: Vec<String>,
    pub silent: bool,
}

#[derive(Default)]
pub struct FakeServerState {
    pub accounts: HashMap<String, ServerAccount>, // username_lower -> account
    pub devices: HashMap<String, ServerDevice>,   // device_id -> device
    pub tokens: HashMap<String, String>,          // token -> device_id
    pub refresh_tokens: HashMap<String, String>,  // refresh_token -> device_id
    pub tickets: HashMap<String, String>,         // ticket -> device_id
    pub link_sessions: HashMap<String, ServerLinkSession>,
    pub attachments: HashMap<String, Vec<u8>>,
    /// Every registration, oldest first.
    pub push_tokens: Vec<String>,
    pub idempotency_keys: Vec<String>,
    pub sent_requests: Vec<RecordedSendRequest>,
    pub next_overrides: VecDeque<(String, HttpResponse)>, // (path_prefix, response)
    pub fail_send_messages: bool,
    pub reject_refresh: bool,
    pub malformed_reset_response: bool,
    /// Fire `on_open` inside `open_websocket`, before it returns, as a
    /// platform socket may.
    pub open_synchronously: bool,
    /// Runs while an attachment download is being served.
    pub on_attachment_get: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// What one client's network does to its message submissions and uploads. A hanging request resumes once
/// the fault changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fault {
    #[default]
    None,
    /// New sockets and every request fail.
    Offline,
    LoseResponse,
    HangBeforeServer,
    HangAfterServer,
    HangPrekeySync,
    HangUploads,
    /// The server settles every recipient except the sender's own account.
    RefuseOwnDevices,
}

#[derive(Default)]
pub struct Link {
    fault: Mutex<Fault>,
    fault_hits: AtomicUsize,
    requests: AtomicUsize,
    submissions: AtomicUsize,
}

/// One client's connection to the server; clones share the link, [`Self::new_link`] does not.
#[derive(Clone, Default)]
pub struct FakeServerTransport {
    pub state: Arc<Mutex<FakeServerState>>,
    pub link: Arc<Link>,
}

pub struct FakeWsHandle {
    pub server: Arc<Mutex<FakeServerState>>,
    pub device_id: String,
}

impl WebSocketHandle for FakeWsHandle {
    fn send(&self, bytes: Vec<u8>) -> Result<(), ObscuraError> {
        let frame = WebSocketFrame::decode(&bytes[..])
            .map_err(|e| ObscuraError::protocol(e.to_string()))?;
        if let Some(web_socket_frame::Payload::Ack(ack)) = frame.payload {
            let mut st = self.server.lock().unwrap();
            if let Some(dev) = st.devices.get_mut(&self.device_id) {
                dev.mailbox.retain(|env| !ack.message_ids.contains(&env.id));
            }
        }
        Ok(())
    }

    fn close_socket(&self) {
        let mut st = self.server.lock().unwrap();
        if let Some(dev) = st.devices.get_mut(&self.device_id) {
            dev.ws_sink = None;
        }
    }
}

impl FakeServerTransport {
    pub fn new_link(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
            link: Arc::default(),
        }
    }

    pub fn set_fault(&self, fault: Fault) {
        *self.link.fault.lock().unwrap() = fault;
        self.link.fault_hits.store(0, Ordering::SeqCst);
        self.link.submissions.store(0, Ordering::SeqCst);
    }

    /// How often the current fault has taken effect.
    pub fn fault_hits(&self) -> usize {
        self.link.fault_hits.load(Ordering::SeqCst)
    }

    fn hit(&self) {
        self.link.fault_hits.fetch_add(1, Ordering::SeqCst);
    }

    fn fault(&self) -> Fault {
        *self.link.fault.lock().unwrap()
    }

    async fn hang_while(&self, fault: Fault) {
        if self.fault() == fault {
            self.hit();
        }
        while self.fault() == fault {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Requests of any kind this client ever made.
    pub fn requests(&self) -> usize {
        self.link.requests.load(Ordering::SeqCst)
    }

    /// Submissions this client attempted since its fault was last set.
    pub fn submissions(&self) -> usize {
        self.link.submissions.load(Ordering::SeqCst)
    }

    pub fn push_override(&self, path_prefix: &str, response: HttpResponse) {
        self.state
            .lock()
            .unwrap()
            .next_overrides
            .push_back((path_prefix.to_owned(), response));
    }

    pub fn set_fail_send_messages(&self, fail: bool) {
        self.state.lock().unwrap().fail_send_messages = fail;
    }

    pub fn set_reject_refresh(&self, reject: bool) {
        self.state.lock().unwrap().reject_refresh = reject;
    }

    pub fn set_malformed_reset(&self, malformed: bool) {
        self.state.lock().unwrap().malformed_reset_response = malformed;
    }

    pub fn invalidate_access_token(&self, device_id: &str) {
        let mut st = self.state.lock().unwrap();
        let old_tok = st.devices.get_mut(device_id).map(|dev| {
            let old = dev.token.clone();
            dev.token = format!("expired_{}", Uuid::new_v4());
            old
        });
        if let Some(tok) = old_tok {
            st.tokens.remove(&tok);
        }
    }

    pub fn drop_websocket(&self, device_id: &str) {
        let sink = {
            let mut st = self.state.lock().unwrap();
            st.devices.get_mut(device_id).and_then(|d| d.ws_sink.take())
        };
        if let Some(s) = sink {
            s.on_closed("Server closed socket".to_owned());
        }
    }

    pub fn send_text_frame(&self, device_id: &str, text: &str) {
        let sink = {
            let st = self.state.lock().unwrap();
            st.devices.get(device_id).and_then(|d| d.ws_sink.clone())
        };
        if let Some(s) = sink {
            s.on_text(text.to_owned());
        }
    }

    pub fn redeliver_unacked(&self, device_id: &str) {
        let (sink, batch) = {
            let st = self.state.lock().unwrap();
            let Some(dev) = st.devices.get(device_id) else {
                return;
            };
            (dev.ws_sink.clone(), dev.mailbox.clone())
        };
        if let Some(s) = sink
            && !batch.is_empty()
        {
            let frame = WebSocketFrame {
                payload: Some(web_socket_frame::Payload::EnvelopeBatch(EnvelopeBatch {
                    envelopes: batch,
                })),
            };
            s.on_binary(frame.encode_to_vec());
        }
    }
}

#[async_trait]
impl Transport for FakeServerTransport {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ObscuraError> {
        let parsed_url = url::Url::parse(&request.url).unwrap();
        let path = parsed_url.path().to_owned();
        let body_bytes = request.body.clone().unwrap_or_default();

        self.link.requests.fetch_add(1, Ordering::SeqCst);
        let is_submission = path == "/v1/messages";
        let sends = is_submission || path == "/v1/attachments";
        if is_submission {
            self.link.submissions.fetch_add(1, Ordering::SeqCst);
        }
        let fault = self.fault();
        if fault == Fault::Offline {
            self.hit();
            return Err(ObscuraError::connection("offline"));
        }
        if path == "/v1/keys" {
            self.hang_while(Fault::HangPrekeySync).await;
        }
        if path == "/v1/attachments" {
            self.hang_while(Fault::HangUploads).await;
        }
        if sends {
            self.hang_while(Fault::HangBeforeServer).await;
        }

        let mut deliver_after: Vec<(Arc<WebSocketSink>, Vec<u8>)> = Vec::new();
        let response = {
            let mut st = self.state.lock().unwrap();
            if let Some(idx) = st
                .next_overrides
                .iter()
                .position(|(prefix, _)| path.starts_with(prefix))
            {
                let (_, resp) = st.next_overrides.remove(idx).unwrap();
                return Ok(resp);
            }

            let bearer_dev = request
                .headers
                .get("Authorization")
                .and_then(|h| h.strip_prefix("Bearer "))
                .and_then(|t| st.tokens.get(t).cloned());

            match (request.method.as_str(), path.as_str()) {
                ("POST", "/v1/users") => {
                    let v: Value = serde_json::from_slice(&body_bytes).unwrap();
                    let username = v["username"].as_str().unwrap().to_owned();
                    let password = v["password"].as_str().unwrap().to_owned();
                    let name = v["name"].as_str().unwrap().to_owned();
                    let keys: DeviceKeysJson = serde_json::from_value(v).unwrap();
                    let uname_lower = username.to_ascii_lowercase();
                    if let std::collections::hash_map::Entry::Vacant(e) =
                        st.accounts.entry(uname_lower)
                    {
                        let user_id = Uuid::new_v4().to_string();
                        e.insert(ServerAccount {
                            user_id: user_id.clone(),
                            password,
                            identity_key: keys.identity_key.clone(),
                        });
                        let dev_resp =
                            provision_server_device(&mut st, &user_id, &name, true, keys);
                        json_resp(201, dev_resp)
                    } else {
                        json_resp(409, json!({"error": "username taken"}))
                    }
                }
                ("POST", "/v1/session") => {
                    let v: Value = serde_json::from_slice(&body_bytes).unwrap();
                    let username = v["username"].as_str().unwrap();
                    let password = v["password"].as_str().unwrap();
                    let device_id = v["deviceId"].as_str().unwrap();
                    let Some(acc) = st.accounts.get(&username.to_ascii_lowercase()) else {
                        return Ok(json_resp(401, json!({"error": "invalid credentials"})));
                    };
                    if acc.password != password {
                        return Ok(json_resp(401, json!({"error": "invalid credentials"})));
                    }
                    let user_id = acc.user_id.clone();
                    let Some(dev) = st.devices.get_mut(device_id) else {
                        return Ok(json_resp(409, json!({"error": "device mismatch"})));
                    };
                    if dev.user_id != user_id {
                        return Ok(json_resp(409, json!({"error": "device mismatch"})));
                    }
                    let token = format!("tok_{}", Uuid::new_v4());
                    let refresh_token = format!("ref_{}", Uuid::new_v4());
                    let expires_at = (obscura_core::runtime::now_ms() / 1000) + 3600;
                    dev.token = token.clone();
                    dev.refresh_token = refresh_token.clone();
                    dev.expires_at = expires_at;
                    st.tokens.insert(token.clone(), device_id.to_owned());
                    st.refresh_tokens
                        .insert(refresh_token.clone(), device_id.to_owned());
                    json_resp(
                        200,
                        json!({
                            "token": token,
                            "refreshToken": refresh_token,
                            "expiresAt": expires_at,
                            "userId": user_id,
                            "deviceId": device_id,
                        }),
                    )
                }
                ("POST", "/v1/session/refresh") => {
                    if st.reject_refresh {
                        return Ok(json_resp(401, json!({"error": "refresh rejected"})));
                    }
                    let v: Value = serde_json::from_slice(&body_bytes).unwrap();
                    let rtok = v["refreshToken"].as_str().unwrap();
                    let Some(device_id) = st.refresh_tokens.remove(rtok) else {
                        return Ok(json_resp(401, json!({"error": "invalid refresh token"})));
                    };
                    let token = format!("tok_{}", Uuid::new_v4());
                    let refresh_token = format!("ref_{}", Uuid::new_v4());
                    let expires_at = (obscura_core::runtime::now_ms() / 1000) + 3600;
                    let (old_tok, user_id) = {
                        let dev = st.devices.get_mut(&device_id).unwrap();
                        let old = dev.token.clone();
                        dev.token = token.clone();
                        dev.refresh_token = refresh_token.clone();
                        dev.expires_at = expires_at;
                        (old, dev.user_id.clone())
                    };
                    st.tokens.remove(&old_tok);
                    st.tokens.insert(token.clone(), device_id.clone());
                    st.refresh_tokens
                        .insert(refresh_token.clone(), device_id.clone());
                    json_resp(
                        200,
                        json!({
                            "token": token,
                            "refreshToken": refresh_token,
                            "expiresAt": expires_at,
                            "userId": user_id,
                            "deviceId": device_id,
                        }),
                    )
                }
                ("DELETE", "/v1/session") => {
                    if let Some(dev_id) = bearer_dev
                        && let Some(dev) = st.devices.get(&dev_id)
                    {
                        let tok = dev.token.clone();
                        let rtok = dev.refresh_token.clone();
                        st.tokens.remove(&tok);
                        st.refresh_tokens.remove(&rtok);
                    }
                    json_resp(204, json!({}))
                }
                ("POST", "/v1/users/reset") => {
                    if st.malformed_reset_response {
                        return Ok(HttpResponse {
                            status: 200,
                            body: b"{not valid json".to_vec(),
                            retry_after: None,
                        });
                    }
                    let v: Value = serde_json::from_slice(&body_bytes).unwrap();
                    let username = v["username"].as_str().unwrap().to_owned();
                    let password = v["password"].as_str().unwrap().to_owned();
                    let name = v["name"].as_str().unwrap().to_owned();
                    let keys: DeviceKeysJson = serde_json::from_value(v).unwrap();
                    let Some(acc) = st.accounts.get_mut(&username.to_ascii_lowercase()) else {
                        return Ok(json_resp(401, json!({"error": "invalid credentials"})));
                    };
                    if acc.password != password {
                        return Ok(json_resp(401, json!({"error": "invalid credentials"})));
                    }
                    acc.identity_key = keys.identity_key.clone();
                    let user_id = acc.user_id.clone();
                    let old_devs: Vec<String> = st
                        .devices
                        .values()
                        .filter(|d| d.user_id == user_id)
                        .map(|d| d.device_id.clone())
                        .collect();
                    for d_id in old_devs {
                        if let Some(d) = st.devices.remove(&d_id) {
                            st.tokens.remove(&d.token);
                            st.refresh_tokens.remove(&d.refresh_token);
                        }
                    }
                    let dev_resp = provision_server_device(&mut st, &user_id, &name, true, keys);
                    json_resp(200, dev_resp)
                }
                ("POST", "/v1/link-sessions") => {
                    let v: Value = serde_json::from_slice(&body_bytes).unwrap();
                    let username = v["username"].as_str().unwrap();
                    let password = v["password"].as_str().unwrap();
                    let Some(acc) = st.accounts.get(&username.to_ascii_lowercase()) else {
                        return Ok(json_resp(401, json!({"error": "invalid credentials"})));
                    };
                    if acc.password != password {
                        return Ok(json_resp(401, json!({"error": "invalid credentials"})));
                    }
                    let id = format!("ls_{}", Uuid::new_v4());
                    let expires_at = (obscura_core::runtime::now_ms() / 1000) + 600;
                    let user_id = acc.user_id.clone();
                    st.link_sessions.insert(
                        id.clone(),
                        ServerLinkSession {
                            user_id: user_id.clone(),
                            approved_envelope: None,
                        },
                    );
                    json_resp(
                        201,
                        json!({
                            "id": id,
                            "userId": user_id,
                            "expiresAt": expires_at,
                        }),
                    )
                }
                ("PUT", p) if p.starts_with("/v1/link-sessions/") => {
                    let Some(_dev_id) = bearer_dev else {
                        return Ok(json_resp(401, json!({"error": "unauthorized"})));
                    };
                    let ls_id = p.trim_start_matches("/v1/link-sessions/");
                    let Some(ls) = st.link_sessions.get_mut(ls_id) else {
                        return Ok(json_resp(404, json!({"error": "not found"})));
                    };
                    ls.approved_envelope = Some(body_bytes);
                    json_resp(204, json!({}))
                }
                ("GET", p) if p.starts_with("/v1/link-sessions/") => {
                    let ls_id = p.trim_start_matches("/v1/link-sessions/");
                    let Some(ls) = st.link_sessions.get(ls_id) else {
                        return Ok(json_resp(404, json!({"error": "not found"})));
                    };
                    match &ls.approved_envelope {
                        Some(bytes) => HttpResponse {
                            status: 200,
                            body: bytes.clone(),
                            retry_after: None,
                        },
                        None => HttpResponse {
                            status: 204,
                            body: vec![],
                            retry_after: None,
                        },
                    }
                }
                ("POST", "/v1/devices") => {
                    let v: Value = serde_json::from_slice(&body_bytes).unwrap();
                    let name = v["name"].as_str().unwrap().to_owned();
                    let ls_id = v["linkSessionId"].as_str().unwrap().to_owned();
                    let keys: DeviceKeysJson = serde_json::from_value(v).unwrap();
                    let Some(ls) = st.link_sessions.remove(&ls_id) else {
                        return Ok(json_resp(404, json!({"error": "link session not found"})));
                    };
                    let dev_resp =
                        provision_server_device(&mut st, &ls.user_id, &name, false, keys);
                    json_resp(201, dev_resp)
                }
                ("GET", "/v1/devices") => {
                    let Some(dev_id) = bearer_dev else {
                        return Ok(json_resp(401, json!({"error": "unauthorized"})));
                    };
                    let user_id = st.devices.get(&dev_id).unwrap().user_id.clone();
                    let mut devs: Vec<Value> = st
                        .devices
                        .values()
                        .filter(|d| d.user_id == user_id)
                        .map(|d| {
                            json!({
                                "deviceId": d.device_id,
                                "name": d.name,
                                "isPrimary": d.is_primary,
                            })
                        })
                        .collect();
                    devs.sort_by(|a, b| {
                        a["deviceId"]
                            .as_str()
                            .unwrap()
                            .cmp(b["deviceId"].as_str().unwrap())
                    });
                    json_resp(200, json!({ "devices": devs }))
                }
                ("DELETE", p) if p.starts_with("/v1/devices/") => {
                    let Some(_caller_dev) = bearer_dev else {
                        return Ok(json_resp(401, json!({"error": "unauthorized"})));
                    };
                    let target_dev = p.trim_start_matches("/v1/devices/");
                    if let Some(d) = st.devices.remove(target_dev) {
                        st.tokens.remove(&d.token);
                        st.refresh_tokens.remove(&d.refresh_token);
                        json_resp(204, json!({}))
                    } else {
                        json_resp(404, json!({"error": "not found"}))
                    }
                }
                ("GET", "/v1/keys") => {
                    let Some(dev_id) = bearer_dev else {
                        return Ok(json_resp(401, json!({"error": "unauthorized"})));
                    };
                    let dev = st.devices.get(&dev_id).unwrap();
                    json_resp(
                        200,
                        serde_json::to_value(PreKeyCounts {
                            one_time: dev.one_time_pre_keys.len() as u32,
                            kyber: dev.kyber_pre_keys.len() as u32,
                        })
                        .unwrap(),
                    )
                }
                ("POST", "/v1/keys") => {
                    let Some(dev_id) = bearer_dev else {
                        return Ok(json_resp(401, json!({"error": "unauthorized"})));
                    };
                    let upload: PreKeyUploadJson = serde_json::from_slice(&body_bytes).unwrap();
                    let dev = st.devices.get_mut(&dev_id).unwrap();
                    if let Some(spk) = upload.signed_pre_key {
                        dev.signed_pre_key = spk;
                    }
                    if let Some(lr) = upload.last_resort_kyber_pre_key {
                        dev.last_resort_kyber_pre_key = lr;
                    }
                    if !upload.one_time_pre_keys.is_empty() {
                        dev.one_time_pre_keys = upload.one_time_pre_keys.into();
                    }
                    if !upload.kyber_pre_keys.is_empty() {
                        dev.kyber_pre_keys = upload.kyber_pre_keys.into();
                    }
                    json_resp(204, json!({}))
                }
                ("GET", p) if p.starts_with("/v1/keys/") => {
                    let Some(_caller_dev) = bearer_dev else {
                        return Ok(json_resp(401, json!({"error": "unauthorized"})));
                    };
                    let rest = p.trim_start_matches("/v1/keys/");
                    let parts: Vec<&str> = rest.split('/').collect();
                    let target_uid = parts[0];
                    let single_dev = if parts.len() == 3 && parts[1] == "devices" {
                        Some(parts[2])
                    } else {
                        None
                    };
                    let mut dev_ids: Vec<String> = st
                        .devices
                        .values()
                        .filter(|d| {
                            d.user_id == target_uid && single_dev.is_none_or(|sd| sd == d.device_id)
                        })
                        .map(|d| d.device_id.clone())
                        .collect();
                    dev_ids.sort();
                    if dev_ids.is_empty() {
                        return Ok(json_resp(404, json!({"error": "no devices"})));
                    }
                    let mut bundles = Vec::new();
                    for did in dev_ids {
                        let dev = st.devices.get_mut(&did).unwrap();
                        bundles.push(consume_device_bundle(dev));
                    }
                    if single_dev.is_some() {
                        json_resp(200, bundles.into_iter().next().unwrap())
                    } else {
                        json_resp(200, json!({ "bundles": bundles }))
                    }
                }
                ("POST", "/v1/messages") => {
                    let Some(sender_dev_id) = bearer_dev else {
                        return Ok(json_resp(401, json!({"error": "unauthorized"})));
                    };
                    if st.fail_send_messages {
                        return Ok(json_resp(500, json!({"error": "send disabled"})));
                    }
                    if let Some(idem) = request.headers.get("Idempotency-Key") {
                        st.idempotency_keys.push(idem.clone());
                    }
                    let sender_user_id = st.devices.get(&sender_dev_id).unwrap().user_id.clone();
                    let req = SendMessageRequest::decode(&body_bytes[..]).unwrap();
                    let submissions: usize =
                        req.recipients.iter().map(|r| r.submissions.len()).sum();
                    if req.recipients.len() > 100 || submissions > 100 {
                        return Ok(json_resp(413, json!({"error": "payload too large"})));
                    }
                    st.sent_requests.push(RecordedSendRequest {
                        sender_user_id: sender_user_id.clone(),
                        recipient_user_ids: req
                            .recipients
                            .iter()
                            .filter_map(|r| uuid_string(&r.user_id))
                            .collect(),
                        silent: req.silent,
                    });
                    let mut resp = SendMessageResponse::default();

                    for recipient in req.recipients {
                        let rec_uid = uuid_string(&recipient.user_id).unwrap();
                        let current_devs: std::collections::HashSet<String> = st
                            .devices
                            .values()
                            .filter(|d| d.user_id == rec_uid && d.device_id != sender_dev_id)
                            .map(|d| d.device_id.clone())
                            .collect();

                        let mut valid_subs = Vec::new();
                        let mut targeted = std::collections::HashSet::new();
                        for sub in recipient.submissions {
                            let did = uuid_string(&sub.device_id).unwrap();
                            if current_devs.contains(&did) {
                                targeted.insert(did);
                                valid_subs.push(sub);
                            } else {
                                resp.invalid_device_ids.push(sub.device_id);
                            }
                        }

                        let refused = fault == Fault::RefuseOwnDevices && rec_uid == sender_user_id;
                        if targeted != current_devs || refused {
                            if refused {
                                self.hit();
                                targeted.clear();
                            }
                            let mut missing: Vec<Vec<u8>> = current_devs
                                .difference(&targeted)
                                .map(|d| uuid_to_bytes(d).unwrap())
                                .collect();
                            missing.sort();
                            resp.device_mismatches
                                .push(send_message_response::DeviceMismatch {
                                    user_id: recipient.user_id,
                                    missing_device_ids: missing,
                                });
                            continue;
                        }

                        for sub in valid_subs {
                            let did = uuid_string(&sub.device_id).unwrap();
                            let env = Envelope {
                                id: uuid_to_bytes(&Uuid::new_v4().to_string()).unwrap(),
                                sender_user_id: uuid_to_bytes(&sender_user_id).unwrap(),
                                sender_device_id: uuid_to_bytes(&sender_dev_id).unwrap(),
                                timestamp: obscura_core::runtime::now_ms() as u64,
                                message: sub.message,
                            };
                            if let Some(target_dev) = st.devices.get_mut(&did) {
                                target_dev.mailbox.push(env.clone());
                                if let Some(ref sink) = target_dev.ws_sink {
                                    let frame = WebSocketFrame {
                                        payload: Some(web_socket_frame::Payload::EnvelopeBatch(
                                            EnvelopeBatch {
                                                envelopes: vec![env],
                                            },
                                        )),
                                    };
                                    deliver_after.push((Arc::clone(sink), frame.encode_to_vec()));
                                }
                            }
                        }
                    }

                    HttpResponse {
                        status: 200,
                        body: resp.encode_to_vec(),
                        retry_after: None,
                    }
                }
                ("POST", "/v1/attachments") => {
                    let Some(_dev_id) = bearer_dev else {
                        return Ok(json_resp(401, json!({"error": "unauthorized"})));
                    };
                    let id = Uuid::new_v4().to_string();
                    st.attachments.insert(id.clone(), body_bytes);
                    json_resp(201, json!({ "id": id }))
                }
                ("GET", p) if p.starts_with("/v1/attachments/") => {
                    let Some(_dev_id) = bearer_dev else {
                        return Ok(json_resp(401, json!({"error": "unauthorized"})));
                    };
                    let id = p.trim_start_matches("/v1/attachments/");
                    let Some(bytes) = st.attachments.get(id).cloned() else {
                        return Ok(json_resp(404, json!({"error": "not found"})));
                    };
                    if let Some(hook) = st.on_attachment_get.clone() {
                        hook();
                    }
                    HttpResponse {
                        status: 200,
                        body: bytes,
                        retry_after: None,
                    }
                }
                ("PUT", "/v1/push-token") => {
                    if bearer_dev.is_none() {
                        return Ok(json_resp(401, json!({"error": "unauthorized"})));
                    }
                    let body: Value = serde_json::from_slice(&body_bytes).unwrap();
                    let token = body["token"].as_str().unwrap_or_default();
                    let platform = body["platform"].as_str().unwrap_or_default();
                    if token.is_empty() || !matches!(platform, "fcm" | "apns") {
                        return Ok(json_resp(
                            400,
                            json!({"error": "token and valid platform required"}),
                        ));
                    }
                    st.push_tokens.push(token.to_owned());
                    json_resp(204, json!({}))
                }
                ("POST", "/v1/gateway/ticket") => {
                    let Some(dev_id) = bearer_dev else {
                        return Ok(json_resp(401, json!({"error": "unauthorized"})));
                    };
                    let ticket = format!("tkt_{}", Uuid::new_v4());
                    st.tickets.insert(ticket.clone(), dev_id);
                    json_resp(200, json!({ "ticket": ticket }))
                }
                _ => json_resp(404, json!({"error": "unknown route"})),
            }
        };

        for (sink, frame_bytes) in deliver_after {
            sink.on_binary(frame_bytes);
        }

        if sends {
            self.hang_while(Fault::HangAfterServer).await;
        }
        if sends && fault == Fault::LoseResponse {
            self.hit();
            return Err(ObscuraError::connection("response lost"));
        }
        Ok(response)
    }

    fn open_websocket(
        &self,
        url: String,
        sink: Arc<WebSocketSink>,
    ) -> Result<Arc<dyn WebSocketHandle>, ObscuraError> {
        if self.fault() == Fault::Offline {
            return Err(ObscuraError::connection("offline"));
        }
        let parsed = url::Url::parse(&url).unwrap();
        let ticket = parsed
            .query_pairs()
            .find(|(k, _)| k == "ticket")
            .map(|(_, v)| v.into_owned())
            .ok_or_else(|| ObscuraError::connection("Missing ticket"))?;

        let (device_id, queued, open_synchronously) = {
            let mut st = self.state.lock().unwrap();
            let open_synchronously = st.open_synchronously;
            let dev_id = st
                .tickets
                .remove(&ticket)
                .ok_or_else(|| ObscuraError::connection("Invalid ticket"))?;
            let dev = st
                .devices
                .get_mut(&dev_id)
                .ok_or_else(|| ObscuraError::connection("Unknown device"))?;
            dev.ws_sink = Some(Arc::clone(&sink));
            (dev_id, dev.mailbox.clone(), open_synchronously)
        };

        if open_synchronously {
            sink.on_open();
        }
        let sink_clone = Arc::clone(&sink);
        obscura_core::runtime::spawn(async move {
            sink_clone.on_open();
            if !queued.is_empty() {
                let frame = WebSocketFrame {
                    payload: Some(web_socket_frame::Payload::EnvelopeBatch(EnvelopeBatch {
                        envelopes: queued,
                    })),
                };
                sink_clone.on_binary(frame.encode_to_vec());
            }
        });

        Ok(Arc::new(FakeWsHandle {
            server: Arc::clone(&self.state),
            device_id,
        }))
    }
}

pub fn provision_server_device(
    st: &mut FakeServerState,
    user_id: &str,
    name: &str,
    is_primary: bool,
    keys: DeviceKeysJson,
) -> Value {
    let device_id = Uuid::new_v4().to_string();
    let token = format!("tok_{}", Uuid::new_v4());
    let refresh_token = format!("ref_{}", Uuid::new_v4());
    let expires_at = (obscura_core::runtime::now_ms() / 1000) + 3600;
    st.tokens.insert(token.clone(), device_id.clone());
    st.refresh_tokens
        .insert(refresh_token.clone(), device_id.clone());
    st.devices.insert(
        device_id.clone(),
        ServerDevice {
            device_id: device_id.clone(),
            user_id: user_id.to_owned(),
            name: name.to_owned(),
            is_primary,
            registration_id: keys.registration_id,
            identity_key: keys.identity_key,
            signed_pre_key: keys.signed_pre_key,
            last_resort_kyber_pre_key: keys.last_resort_kyber_pre_key,
            one_time_pre_keys: keys.one_time_pre_keys.into(),
            kyber_pre_keys: keys.kyber_pre_keys.into(),
            token: token.clone(),
            refresh_token: refresh_token.clone(),
            expires_at,
            mailbox: Vec::new(),
            ws_sink: None,
        },
    );
    json!({
        "token": token,
        "refreshToken": refresh_token,
        "expiresAt": expires_at,
        "userId": user_id,
        "deviceId": device_id,
    })
}

pub fn consume_device_bundle(dev: &mut ServerDevice) -> Value {
    let otp = dev.one_time_pre_keys.pop_front();
    let kyber = dev
        .kyber_pre_keys
        .pop_front()
        .unwrap_or_else(|| dev.last_resort_kyber_pre_key.clone());
    json!({
        "deviceId": dev.device_id,
        "registrationId": dev.registration_id,
        "identityKey": dev.identity_key,
        "signedPreKey": dev.signed_pre_key,
        "kyberPreKey": kyber,
        "oneTimePreKey": otp,
    })
}

pub fn json_resp(status: u16, body: Value) -> HttpResponse {
    HttpResponse {
        status,
        body: serde_json::to_vec(&body).unwrap(),
        retry_after: None,
    }
}

pub struct ClientHarness {
    pub net: FakeServerTransport,
    pub client: Arc<ObscuraClient>,
    pub storage: Arc<MemorySessionStorage>,
    pub logger: Arc<TestLogger>,
    pub listener: Arc<TestListener>,
}

impl ClientHarness {
    /// Waits for the delivery pass that is due, whether or not it gets through.
    pub async fn delivery_pass(&self) {
        self.client.wait_for_delivery(Duration::from_secs(5)).await;
    }
}

/// SOI, one scan, EOI: the smallest JPEG the metadata stripper accepts.
pub const JPEG: &[u8] = b"\xff\xd8\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x12\x34\xff\xd9";

pub fn make_client(
    server: &FakeServerTransport,
    device_name: &str,
    cache_dir: Option<String>,
) -> ClientHarness {
    make_client_with_clock(server, device_name, cache_dir, Arc::new(wall_clock_ms))
}

pub fn wall_clock_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

pub fn make_client_with_clock(
    server: &FakeServerTransport,
    device_name: &str,
    cache_dir: Option<String>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
) -> ClientHarness {
    open_client(
        server,
        device_name,
        cache_dir,
        Arc::new(MemorySessionStorage::default()),
        None,
        clock,
    )
}

pub fn open_client(
    server: &FakeServerTransport,
    device_name: &str,
    cache_dir: Option<String>,
    storage: Arc<MemorySessionStorage>,
    database_path: Option<String>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
) -> ClientHarness {
    let net = server.new_link();
    let logger = Arc::new(TestLogger::default());
    let listener = Arc::new(TestListener::default());
    let database_key = if database_path.is_some() {
        vec![7; 32]
    } else {
        vec![]
    };
    let client = ObscuraClient::open_with_clock(
        ObscuraClientConfig {
            api_url: "https://obscura.test".to_owned(),
            database_path,
            database_key,
            device_name: device_name.to_owned(),
            attachment_cache_dir: cache_dir,
            push_platform: PushPlatform::Fcm,
        },
        Arc::clone(&storage) as Arc<dyn SessionStorage>,
        Arc::new(net.clone()) as Arc<dyn Transport>,
        Arc::clone(&logger) as Arc<dyn ObscuraLogger>,
        Arc::clone(&listener) as Arc<dyn ClientEventListener>,
        clock,
    )
    .unwrap();
    client.set_delivery_retry_base(Duration::from_millis(20));
    ClientHarness {
        net,
        client,
        storage,
        logger,
        listener,
    }
}

pub async fn wait_until(mut cond: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(cond(), "condition did not become true within timeout");
}

/// Awaits `cond` rather than blocking on it: `block_on` inside a task that has used up its tokio
/// budget spins forever.
pub async fn eventually(mut cond: impl AsyncFnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while tokio::time::Instant::now() < deadline {
        if cond().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    cond().await
}

pub async fn setup_accepted_friends(
    server: &FakeServerTransport,
    alice_cache: Option<String>,
    bob_cache: Option<String>,
) -> (ClientHarness, ClientHarness, String, String) {
    let alice = make_client(server, "Alice", alice_cache);
    let bob = make_client(server, "Bob", bob_cache);

    alice
        .client
        .register("alice".to_owned(), "pass123".to_owned())
        .await
        .unwrap();
    bob.client
        .register("bob".to_owned(), "pass456".to_owned())
        .await
        .unwrap();
    alice.client.connect().await.unwrap();
    bob.client.connect().await.unwrap();
    befriend(&alice, &bob).await;

    let alice_uid = alice.client.user_id().unwrap();
    let bob_uid = bob.client.user_id().unwrap();
    (alice, bob, alice_uid, bob_uid)
}

pub async fn link_secondary_device(
    server: &FakeServerTransport,
    primary: &ClientHarness,
    username: &str,
    password: &str,
    device_name: &str,
    cache_dir: Option<String>,
) -> ClientHarness {
    let secondary = make_client(server, device_name, cache_dir);
    let link_req = secondary
        .client
        .begin_link(
            username.to_owned(),
            password.to_owned(),
            device_name.to_owned(),
        )
        .await
        .unwrap();
    assert_eq!(link_code_device_name(link_req.code()).unwrap(), device_name);
    primary.client.approve_link(link_req.code()).await.unwrap();
    secondary.client.complete_link(link_req).await.unwrap();
    secondary
}

/// Deletes every device of an account, as when its user is gone. Its clients must be shut down.
pub fn remove_devices_of(server: &FakeServerTransport, user_id: &str) {
    let mut st = server.state.lock().unwrap();
    st.devices.retain(|_, d| d.user_id != user_id);
}

pub async fn registered(server: &FakeServerTransport, name: &str) -> ClientHarness {
    let harness = make_client(server, name, None);
    harness
        .client
        .register(name.to_lowercase(), "pass1234".to_owned())
        .await
        .unwrap();
    harness.client.connect().await.unwrap();
    harness
}

pub async fn friend_status(who: &ClientHarness, user_id: &str) -> Option<FriendStatus> {
    let friends = who.client.get_friends().await.unwrap();
    friends
        .iter()
        .find(|f| f.user_id == user_id)
        .map(|f| f.status)
}

pub async fn befriend(requester: &ClientHarness, accepter: &ClientHarness) {
    let requester_uid = requester.client.user_id().unwrap();
    let accepter_uid = accepter.client.user_id().unwrap();
    requester
        .client
        .add_friend_by_code(accepter.client.friend_code().unwrap())
        .await
        .unwrap();
    assert!(eventually(async || friend_status(accepter, &requester_uid).await.is_some()).await);
    accepter.client.accept_friend(requester_uid).await.unwrap();
    assert!(
        eventually(async || {
            friend_status(requester, &accepter_uid).await == Some(FriendStatus::Accepted)
        })
        .await
    );
}
