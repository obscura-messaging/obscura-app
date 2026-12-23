use std::collections::{HashMap, VecDeque};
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
use obscura_core::redact::redact_ids;
use obscura_core::types::{
    AttachmentRef, AuthState, ConnectionState, ConversationContent, EntryModel, FriendIdentity,
    FriendStatus, IdentityVerification, LoginScenario, MediaType, ObscuraClientConfig,
    PushPlatform,
};
use obscura_core::wire::uuid_codec::{uuid_string, uuid_to_bytes};
use obscura_core::{
    GenericNotice, ObscuraClient, PushDrainOutcome, link_code_device_name, validate_username,
};
use prost::Message as _;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Default)]
struct MemorySessionStorage {
    data: Mutex<Option<PersistedSession>>,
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
struct TestLogger {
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
struct TestListener {
    pub auth_states: Mutex<Vec<AuthState>>,
    pub conn_states: Mutex<Vec<ConnectionState>>,
    pub friends_changes: Mutex<u32>,
    pub identity_changes: Mutex<u32>,
    pub friend_requests_received: Mutex<u32>,
    pub models_received: Mutex<Vec<EntryModel>>,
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
    fn on_message_received(&self, model: EntryModel) {
        self.models_received.lock().unwrap().push(model);
    }
    fn on_peer_typing_changed(&self, peer_user_id: String, is_typing: bool) {
        self.typing_events
            .lock()
            .unwrap()
            .push((peer_user_id, is_typing));
    }
}

struct ServerAccount {
    user_id: String,
    password: String,
    identity_key: String,
}

struct ServerDevice {
    device_id: String,
    user_id: String,
    name: String,
    is_primary: bool,
    registration_id: u32,
    identity_key: String,
    signed_pre_key: SignedPreKeyJson,
    last_resort_kyber_pre_key: KyberPreKeyJson,
    one_time_pre_keys: VecDeque<OneTimePreKeyJson>,
    kyber_pre_keys: VecDeque<KyberPreKeyJson>,
    token: String,
    refresh_token: String,
    expires_at: i64,
    mailbox: Vec<Envelope>,
    ws_sink: Option<Arc<WebSocketSink>>,
}

struct ServerLinkSession {
    user_id: String,
    approved_envelope: Option<Vec<u8>>,
}

struct RecordedSendRequest {
    sender_user_id: String,
    recipient_user_ids: Vec<String>,
    silent: bool,
}

#[derive(Default)]
struct FakeServerState {
    accounts: HashMap<String, ServerAccount>, // username_lower -> account
    devices: HashMap<String, ServerDevice>,   // device_id -> device
    tokens: HashMap<String, String>,          // token -> device_id
    refresh_tokens: HashMap<String, String>,  // refresh_token -> device_id
    tickets: HashMap<String, String>,         // ticket -> device_id
    link_sessions: HashMap<String, ServerLinkSession>,
    attachments: HashMap<String, Vec<u8>>,
    idempotency_keys: Vec<String>,
    sent_requests: Vec<RecordedSendRequest>,
    next_overrides: VecDeque<(String, HttpResponse)>, // (path_prefix, response)
    fail_send_messages: bool,
    reject_refresh: bool,
    malformed_reset_response: bool,
    /// Fire `on_open` inside `open_websocket`, before it returns, as a
    /// platform socket may.
    open_synchronously: bool,
    /// Runs while an attachment download is being served.
    on_attachment_get: Option<Arc<dyn Fn() + Send + Sync>>,
}

#[derive(Clone, Default)]
struct FakeServerTransport {
    state: Arc<Mutex<FakeServerState>>,
}

struct FakeWsHandle {
    server: Arc<Mutex<FakeServerState>>,
    device_id: String,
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

                        if targeted != current_devs {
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

        Ok(response)
    }

    fn open_websocket(
        &self,
        url: String,
        sink: Arc<WebSocketSink>,
    ) -> Result<Arc<dyn WebSocketHandle>, ObscuraError> {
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

fn provision_server_device(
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

fn consume_device_bundle(dev: &mut ServerDevice) -> Value {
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

fn json_resp(status: u16, body: Value) -> HttpResponse {
    HttpResponse {
        status,
        body: serde_json::to_vec(&body).unwrap(),
        retry_after: None,
    }
}

struct ClientHarness {
    pub client: Arc<ObscuraClient>,
    pub storage: Arc<MemorySessionStorage>,
    pub logger: Arc<TestLogger>,
    pub listener: Arc<TestListener>,
}

fn make_client(
    server: &FakeServerTransport,
    device_name: &str,
    cache_dir: Option<String>,
) -> ClientHarness {
    make_client_with_clock(server, device_name, cache_dir, Arc::new(wall_clock_ms))
}

fn wall_clock_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn make_client_with_clock(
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

fn open_client(
    server: &FakeServerTransport,
    device_name: &str,
    cache_dir: Option<String>,
    storage: Arc<MemorySessionStorage>,
    database_path: Option<String>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
) -> ClientHarness {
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
        Arc::new(server.clone()) as Arc<dyn Transport>,
        Arc::clone(&logger) as Arc<dyn ObscuraLogger>,
        Arc::clone(&listener) as Arc<dyn ClientEventListener>,
        clock,
    )
    .unwrap();
    ClientHarness {
        client,
        storage,
        logger,
        listener,
    }
}

async fn wait_until(mut cond: impl FnMut() -> bool) {
    for _ in 0..100 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(cond(), "condition did not become true within timeout");
}

async fn setup_accepted_friends(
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

    let alice_uid = alice.client.user_id().unwrap();
    let bob_uid = bob.client.user_id().unwrap();

    alice
        .client
        .add_friend_by_code(bob.client.friend_code().unwrap())
        .await
        .unwrap();
    wait_until(|| {
        !futures::executor::block_on(bob.client.get_friends())
            .unwrap()
            .is_empty()
    })
    .await;
    bob.client.accept_friend(alice_uid.clone()).await.unwrap();
    wait_until(|| {
        futures::executor::block_on(alice.client.get_friends())
            .unwrap()
            .first()
            .is_some_and(|f| f.status == FriendStatus::Accepted)
    })
    .await;

    (alice, bob, alice_uid, bob_uid)
}

async fn link_secondary_device(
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

#[tokio::test]
async fn connect_completes_when_socket_opens_before_open_websocket_returns() {
    let server = FakeServerTransport::default();
    server.state.lock().unwrap().open_synchronously = true;
    let alice = make_client(&server, "Alice Phone", None);
    alice
        .client
        .register("alice".to_owned(), "secret123".to_owned())
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(5), alice.client.connect())
        .await
        .expect("connect must not miss an open that lands before it subscribes")
        .unwrap();
    assert_eq!(alice.client.connection_state(), ConnectionState::Connected);

    alice.client.shutdown().await;
}

#[tokio::test]
async fn registration_and_login_scenarios() {
    let server = FakeServerTransport::default();
    let temp = tempfile::tempdir().unwrap();

    // Register Alice primary
    let alice_primary = make_client(
        &server,
        "Alice Phone",
        Some(temp.path().join("alice1").to_string_lossy().into_owned()),
    );
    alice_primary
        .client
        .register("alice".to_owned(), "secret123".to_owned())
        .await
        .unwrap();
    assert_eq!(alice_primary.client.auth_state(), AuthState::Authenticated);
    assert!(alice_primary.client.is_primary().await.unwrap());
    alice_primary.client.connect().await.unwrap();
    assert_eq!(
        alice_primary.client.connection_state(),
        ConnectionState::Connected
    );

    // Login outcomes on unprovisioned client (Alice iPad)
    let alice_ipad = make_client(
        &server,
        "Alice iPad",
        Some(temp.path().join("alice2").to_string_lossy().into_owned()),
    );
    assert_eq!(
        alice_ipad
            .client
            .login("alice".to_owned(), "wrongpass".to_owned())
            .await
            .unwrap(),
        LoginScenario::InvalidCredentials
    );
    assert_eq!(
        alice_ipad
            .client
            .login("alice".to_owned(), "secret123".to_owned())
            .await
            .unwrap(),
        LoginScenario::LinkRequired
    );

    // Link, list devices, unlink, then verify DeviceMismatch on subsequent login
    let link_req = alice_ipad
        .client
        .begin_link(
            "alice".to_owned(),
            "secret123".to_owned(),
            "Alice iPad".to_owned(),
        )
        .await
        .unwrap();
    alice_primary
        .client
        .approve_link(link_req.code())
        .await
        .unwrap();
    alice_ipad.client.complete_link(link_req).await.unwrap();

    let own_devices = alice_primary.client.devices().await.unwrap();
    assert_eq!(own_devices.len(), 2);
    let ipad_dev_id = alice_ipad.client.device_id().unwrap();
    alice_primary
        .client
        .unlink_device(ipad_dev_id)
        .await
        .unwrap();

    // Now if Alice iPad logs out and tries to log back in, server returns 409 -> DeviceMismatch
    alice_ipad.client.logout().await.unwrap();
    assert_eq!(
        alice_ipad
            .client
            .login("alice".to_owned(), "secret123".to_owned())
            .await
            .unwrap(),
        LoginScenario::DeviceMismatch
    );

    alice_primary.client.shutdown().await;
    alice_ipad.client.shutdown().await;
}

#[tokio::test]
async fn device_linking_transfers_identity_friends_and_history_sync() {
    let server = FakeServerTransport::default();
    let temp = tempfile::tempdir().unwrap();

    let alice_primary = make_client(
        &server,
        "Alice Phone",
        Some(temp.path().join("alice1").to_string_lossy().into_owned()),
    );
    alice_primary
        .client
        .register("alice".to_owned(), "secret123".to_owned())
        .await
        .unwrap();
    alice_primary.client.connect().await.unwrap();

    let bob = make_client(
        &server,
        "Bob Phone",
        Some(temp.path().join("bob").to_string_lossy().into_owned()),
    );
    bob.client
        .register("bob".to_owned(), "secret456".to_owned())
        .await
        .unwrap();
    bob.client.connect().await.unwrap();

    let bob_code = bob.client.friend_code().unwrap();
    alice_primary
        .client
        .add_friend_by_code(bob_code)
        .await
        .unwrap();

    let alice_uid = alice_primary.client.user_id().unwrap();
    let bob_uid = bob.client.user_id().unwrap();

    wait_until(|| {
        *bob.listener.friend_requests_received.lock().unwrap() == 1
            && futures::executor::block_on(bob.client.get_friends())
                .unwrap()
                .iter()
                .any(|f| f.user_id == alice_uid && f.status == FriendStatus::PendingReceived)
    })
    .await;
    assert_eq!(*bob.listener.friend_requests_received.lock().unwrap(), 1);

    bob.client.accept_friend(alice_uid.clone()).await.unwrap();
    wait_until(|| {
        futures::executor::block_on(alice_primary.client.get_friends())
            .unwrap()
            .iter()
            .any(|f| f.user_id == bob_uid && f.status == FriendStatus::Accepted)
    })
    .await;

    // Alice sends a message and updates profile before linking her iPad
    alice_primary
        .client
        .send_message(bob_uid.clone(), "Hello before link!".to_owned())
        .await
        .unwrap();
    alice_primary
        .client
        .update_profile("Alice Wonderland".to_owned(), "Curiouser".to_owned())
        .await
        .unwrap();

    // Link Alice iPad with approval from Alice Phone
    let alice_ipad = link_secondary_device(
        &server,
        &alice_primary,
        "alice",
        "secret123",
        "Alice iPad",
        Some(temp.path().join("alice2").to_string_lossy().into_owned()),
    )
    .await;

    assert_eq!(alice_ipad.client.auth_state(), AuthState::Authenticated);
    assert!(!alice_ipad.client.is_primary().await.unwrap());
    assert_eq!(alice_ipad.client.get_friends().await.unwrap().len(), 1);
    assert_eq!(alice_ipad.client.get_messages().await.unwrap().len(), 1);
    assert_eq!(
        alice_ipad.client.get_messages().await.unwrap()[0].content,
        ConversationContent::Message {
            text: "Hello before link!".to_owned(),
        }
    );
    assert_eq!(alice_ipad.client.get_profiles().await.unwrap().len(), 1);

    // Bob sends a message to Alice -> fanout discovers Alice iPad via device_mismatches and delivers to both!
    bob.client
        .send_message(alice_uid.clone(), "Hi both devices!".to_owned())
        .await
        .unwrap();

    wait_until(|| {
        futures::executor::block_on(alice_primary.client.get_messages())
            .unwrap()
            .len()
            == 2
            && futures::executor::block_on(alice_ipad.client.get_messages())
                .unwrap()
                .len()
                == 2
    })
    .await;

    alice_primary.client.shutdown().await;
    alice_ipad.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn cancel_link_aborts_pending_link() {
    let server = FakeServerTransport::default();
    let alice_primary = make_client(&server, "Alice Phone", None);
    alice_primary
        .client
        .register("alice".to_owned(), "secret123".to_owned())
        .await
        .unwrap();

    let alice_ipad = make_client(&server, "Alice iPad", None);

    // Cancel while complete_link is actively waiting for approval.
    let req_to_cancel = alice_ipad
        .client
        .begin_link(
            "alice".to_owned(),
            "secret123".to_owned(),
            "Alice iPad".to_owned(),
        )
        .await
        .unwrap();
    let ipad_clone = Arc::clone(&alice_ipad.client);
    let link_task =
        obscura_core::runtime::spawn(async move { ipad_clone.complete_link(req_to_cancel).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    alice_ipad.client.cancel_link().await;
    let cancel_res = link_task.await.unwrap();
    assert!(matches!(cancel_res, Err(ObscuraError::LinkFailed { .. })));

    // A cancel that lands before complete_link starts still cancels the request.
    let req_cancelled_early = alice_ipad
        .client
        .begin_link(
            "alice".to_owned(),
            "secret123".to_owned(),
            "Alice iPad".to_owned(),
        )
        .await
        .unwrap();
    alice_ipad.client.cancel_link().await;
    let early_res = tokio::time::timeout(
        Duration::from_secs(5),
        alice_ipad.client.complete_link(req_cancelled_early),
    )
    .await
    .expect("complete_link on a cancelled request must not wait for approval");
    assert!(matches!(early_res, Err(ObscuraError::LinkFailed { .. })));

    alice_primary.client.shutdown().await;
    alice_ipad.client.shutdown().await;
}

#[tokio::test]
async fn crossed_friend_requests_and_pending_friend_replies_crash_recovery() {
    let server = FakeServerTransport::default();
    let alice = make_client(&server, "Alice", None);
    let bob = make_client(&server, "Bob", None);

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

    let _alice_uid = alice.client.user_id().unwrap();
    let alice_dev = alice.client.device_id().unwrap();

    // Put Alice in PENDING_SENT toward Bob locally
    alice
        .client
        .add_friend_by_code(bob.client.friend_code().unwrap())
        .await
        .unwrap();
    wait_until(|| {
        !futures::executor::block_on(bob.client.get_friends())
            .unwrap()
            .is_empty()
    })
    .await;

    // Clear Bob's friend store to simulate crossed request where Bob also sends a FRIEND_REQUEST to Alice,
    // while Alice's outbound POST /v1/messages fails on the first delivery!
    server.set_fail_send_messages(true);

    // Craft an incoming FRIEND_REQUEST from Bob to Alice:
    // First let Bob send a normal friend accept when send_messages is enabled, or let's use Bob's accept_friend:
    // Actually, let's reset Bob's local friend row to null and call add_friend_by_code while send_messages is enabled for Bob's send,
    // then fail Alice's automatic ACCEPT reply!
    server.set_fail_send_messages(false);
    // Push a 500 override for the second /v1/messages call (which is Alice's automatic FriendAccept reply to Bob's FriendRequest)
    // Wait: Bob's add_friend_by_code will call /v1/messages once (to Alice) and once (self-sync).
    // Let's invece have Bob's status be deleted locally so Bob sends a fresh FRIEND_REQUEST to Alice:
    bob.client.wipe_device().await.unwrap();
    bob.client
        .reset_account("bob".to_owned(), "pass456".to_owned())
        .await
        .unwrap();
    bob.client.connect().await.unwrap();

    // Fail Alice's reply when she receives Bob's FRIEND_REQUEST:
    // Bob's add_friend_by_code makes 2 POST /v1/messages calls (1 to Alice, 1 self-sync).
    // Wait: in FakeServerTransport, delivery to Alice's WebSocketSink happens right after Bob's first POST /v1/messages!
    // When Alice receives Bob's FRIEND_REQUEST, Alice is in PENDING_SENT toward Bob, so Alice commits the decrypt
    // and records `pending_friend_replies (envelope_id, bob_uid, 'accept')`, then calls `accept_friend(bob_uid)` which calls POST /v1/messages!
    // Let's make Alice's POST /v1/messages fail by pushing a 500 override right after Bob's request!
    // Even simpler: let's disconnect Alice first so the envelope sits in Alice's server mailbox,
    // then set `fail_send_messages = true` on server, then connect Alice!
    alice.client.disconnect();
    bob.client
        .add_friend_by_code(alice.client.friend_code().unwrap())
        .await
        .unwrap();

    // Now Bob's FRIEND_REQUEST is in Alice's mailbox!
    // Turn on `fail_send_messages = true` so Alice's automatic `accept_friend` follow-up fails!
    server.set_fail_send_messages(true);
    alice.client.connect().await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Alice decrypted Bob's PreKey message (spending the ratchet step!), stored `pending_friend_replies`,
    // and withheld the ack because `accept_friend` failed!
    assert_eq!(
        alice.client.get_friends().await.unwrap()[0].status,
        FriendStatus::PendingSent
    );

    // Now restore network (`fail_send_messages = false`) and redeliver the unacked envelope to Alice!
    // Without `pending_friend_replies`, redelivery would hit `DuplicatedMessage` and never send `FriendAccept` or promote to `Accepted`!
    server.set_fail_send_messages(false);
    server.redeliver_unacked(&alice_dev);

    wait_until(|| {
        futures::executor::block_on(alice.client.get_friends())
            .unwrap()
            .first()
            .is_some_and(|f| f.status == FriendStatus::Accepted)
            && futures::executor::block_on(bob.client.get_friends())
                .unwrap()
                .first()
                .is_some_and(|f| f.status == FriendStatus::Accepted)
    })
    .await;

    assert!(*alice.logger.identity_changes.lock().unwrap() >= 1);

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

fn friend_identity(harness: &ClientHarness, user_id: &str) -> FriendIdentity {
    futures::executor::block_on(harness.client.get_friends())
        .unwrap()
        .into_iter()
        .find(|f| f.user_id == user_id)
        .expect("friend is listed")
        .identity
}

#[tokio::test]
async fn safety_numbers_verification_and_identity_change_after_peer_reset() {
    let server = FakeServerTransport::default();
    let alice = make_client(&server, "Alice", None);
    let bob = make_client(&server, "Bob", None);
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
    let alice_uid = alice.client.user_id().unwrap();
    let bob_uid = bob.client.user_id().unwrap();

    // Not a friend yet: no safety number, nothing to verify.
    assert!(matches!(
        alice.client.safety_number(bob_uid.clone()).await,
        Err(ObscuraError::InvalidArgument { .. })
    ));
    assert!(matches!(
        alice.client.mark_verified(bob_uid.clone()).await,
        Err(ObscuraError::InvalidArgument { .. })
    ));

    alice
        .client
        .add_friend_by_code(bob.client.friend_code().unwrap())
        .await
        .unwrap();
    wait_until(|| {
        futures::executor::block_on(bob.client.get_friends())
            .unwrap()
            .iter()
            .any(|f| f.user_id == alice_uid && f.status == FriendStatus::PendingReceived)
    })
    .await;
    bob.client.accept_friend(alice_uid.clone()).await.unwrap();
    wait_until(|| {
        futures::executor::block_on(alice.client.get_friends())
            .unwrap()
            .iter()
            .any(|f| f.user_id == bob_uid && f.status == FriendStatus::Accepted)
    })
    .await;

    // Symmetric: Alice's view of Bob is Bob's view of Alice.
    let alice_view = alice.client.safety_number(bob_uid.clone()).await.unwrap();
    let bob_view = bob.client.safety_number(alice_uid.clone()).await.unwrap();
    assert_eq!(alice_view.len(), 60);
    assert!(alice_view.bytes().all(|b| b.is_ascii_digit()));
    assert_eq!(alice_view, bob_view);

    // Trust on first use: a new friend is unverified and has no change to acknowledge.
    assert_eq!(friend_identity(&alice, &bob_uid), FriendIdentity::default());
    let friends_changes = *alice.listener.friends_changes.lock().unwrap();
    alice.client.mark_verified(bob_uid.clone()).await.unwrap();
    assert_eq!(
        friend_identity(&alice, &bob_uid).verification,
        IdentityVerification::Verified
    );
    assert_eq!(
        *alice.listener.friends_changes.lock().unwrap(),
        friends_changes + 1
    );
    // Verifying again changes nothing, so no event.
    alice.client.mark_verified(bob_uid.clone()).await.unwrap();
    assert_eq!(
        *alice.listener.friends_changes.lock().unwrap(),
        friends_changes + 1
    );
    assert_eq!(*alice.listener.identity_changes.lock().unwrap(), 0);

    // Bob resets his account: same user id, new identity key.
    bob.client.wipe_device().await.unwrap();
    bob.client
        .reset_account("bob".to_owned(), "pass456".to_owned())
        .await
        .unwrap();
    bob.client.connect().await.unwrap();
    assert_eq!(bob.client.user_id().unwrap(), bob_uid);
    bob.client
        .add_friend_by_code(alice.client.friend_code().unwrap())
        .await
        .unwrap();

    wait_until(|| *alice.listener.identity_changes.lock().unwrap() == 1).await;
    assert_eq!(
        friend_identity(&alice, &bob_uid),
        FriendIdentity {
            verification: IdentityVerification::ChangedSinceVerified,
            unacknowledged_change: true,
        }
    );
    let alice_new_view = alice.client.safety_number(bob_uid.clone()).await.unwrap();
    assert_ne!(alice_new_view, alice_view);
    assert_eq!(
        alice_new_view,
        bob.client.safety_number(alice_uid.clone()).await.unwrap()
    );

    // Acknowledging clears the notice but not the broken verification.
    alice
        .client
        .acknowledge_identity_change(bob_uid.clone())
        .await
        .unwrap();
    assert_eq!(
        friend_identity(&alice, &bob_uid),
        FriendIdentity {
            verification: IdentityVerification::ChangedSinceVerified,
            unacknowledged_change: false,
        }
    );

    // Re-verifying binds to the new key; clearing returns to unverified.
    alice.client.mark_verified(bob_uid.clone()).await.unwrap();
    assert_eq!(
        friend_identity(&alice, &bob_uid).verification,
        IdentityVerification::Verified
    );
    alice.client.clear_verified(bob_uid.clone()).await.unwrap();
    assert_eq!(friend_identity(&alice, &bob_uid), FriendIdentity::default());

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn pix_attachments_encrypt_upload_download_and_cache() {
    let server = FakeServerTransport::default();
    let temp = tempfile::tempdir().unwrap();
    let alice_cache = temp
        .path()
        .join("alice_cache")
        .to_string_lossy()
        .into_owned();
    let bob_cache = temp.path().join("bob_cache").to_string_lossy().into_owned();
    let (alice, bob, _alice_uid, bob_uid) =
        setup_accepted_friends(&server, Some(alice_cache), Some(bob_cache)).await;

    // Capture upload & download_attachment_to_cache
    let capture_src = temp.path().join("photo.jpg");
    // SOI, an EXIF APP1 naming a place, one scan, EOI: the EXIF never leaves the device.
    std::fs::write(
        &capture_src,
        b"\xff\xd8\xff\xe1\x00\x0bExif\0\0GPS\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x12\x34\xff\xd9",
    )
    .unwrap();
    let cap_res = alice
        .client
        .send_capture(
            capture_src.to_string_lossy().into_owned(),
            MediaType::Photo,
            "Look at this".to_owned(),
            Some("{\"y\":0.5}".to_owned()),
            7,
            vec![bob_uid.clone()],
            true,
        )
        .await
        .unwrap();
    assert!(cap_res.undelivered_peer_user_ids.is_empty());
    assert!(!cap_res.story_undelivered);

    wait_until(|| {
        !futures::executor::block_on(bob.client.get_messages())
            .unwrap()
            .is_empty()
            && !futures::executor::block_on(bob.client.get_stories())
                .unwrap()
                .is_empty()
    })
    .await;

    let bob_msgs = bob.client.get_messages().await.unwrap();
    assert_eq!(bob_msgs.len(), 1);
    let pix_att_id = match &bob_msgs[0].content {
        ConversationContent::Pix { attachment, .. } => attachment.id.clone(),
        _ => panic!("expected Pix"),
    };
    assert_eq!(
        bob_msgs[0].content,
        ConversationContent::Pix {
            attachment: AttachmentRef {
                id: pix_att_id,
                media_type: MediaType::Photo,
            },
            caption: Some("Look at this".to_owned()),
            caption_meta: Some("{\"y\":0.5}".to_owned()),
            display_duration: 7,
        }
    );

    let cached_path = bob
        .client
        .download_attachment_to_cache(bob_msgs[0].id.clone())
        .await
        .unwrap();
    assert!(cached_path.ends_with(".jpg"));
    assert_eq!(
        std::fs::read(&cached_path).unwrap(),
        b"\xff\xd8\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x12\x34\xff\xd9"
    );

    // A photo that does not parse as JPEG is refused before anything is uploaded.
    let not_jpeg = temp.path().join("not_jpeg.jpg");
    std::fs::write(&not_jpeg, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").unwrap();
    let refused = alice
        .client
        .send_capture(
            not_jpeg.to_string_lossy().into_owned(),
            MediaType::Photo,
            String::new(),
            None,
            5,
            vec![bob_uid],
            true,
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), "INVALID_ARGUMENT");
    assert_eq!(server.state.lock().unwrap().attachments.len(), 1);

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn seen_receipts_mark_sender_message_viewed() {
    let server = FakeServerTransport::default();
    let (alice, bob, _alice_uid, bob_uid) = setup_accepted_friends(&server, None, None).await;

    alice
        .client
        .send_message(bob_uid, "Read me".to_owned())
        .await
        .unwrap();
    wait_until(|| {
        !futures::executor::block_on(bob.client.get_messages())
            .unwrap()
            .is_empty()
    })
    .await;

    let bob_msgs = bob.client.get_messages().await.unwrap();
    bob.client.mark_seen(bob_msgs[0].id.clone()).await.unwrap();
    wait_until(|| {
        futures::executor::block_on(alice.client.get_messages())
            .unwrap()
            .first()
            .is_some_and(|m| m.viewed_at.is_some())
    })
    .await;

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn outbox_flushes_undelivered_messages_after_failure() {
    let server = FakeServerTransport::default();
    let (alice, bob, _alice_uid, bob_uid) = setup_accepted_friends(&server, None, None).await;

    server.set_fail_send_messages(true);
    let err = alice
        .client
        .send_message(bob_uid, "Queued in outbox".to_owned())
        .await
        .unwrap_err();
    assert_eq!(err.code(), "SEND_FAILED");
    assert!(alice.client.get_messages().await.unwrap().iter().any(|m| {
        m.content
            == ConversationContent::Message {
                text: "Queued in outbox".to_owned(),
            }
    }));

    server.set_fail_send_messages(false);
    let flushed = alice.client.flush_outbox().await.unwrap();
    assert_eq!(flushed, 1);
    wait_until(|| {
        futures::executor::block_on(bob.client.get_messages())
            .unwrap()
            .iter()
            .any(|m| {
                m.content
                    == ConversationContent::Message {
                        text: "Queued in outbox".to_owned(),
                    }
            })
    })
    .await;

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn token_refresh_retries_401_handles_429_and_rejects_invalid_refresh() {
    let server = FakeServerTransport::default();
    let (alice, bob, _alice_uid, bob_uid) = setup_accepted_friends(&server, None, None).await;

    alice
        .client
        .send_message(bob_uid, "Before reset".to_owned())
        .await
        .unwrap();

    // 401 transparent token refresh + retry, and 429 Retry-After retry
    let alice_dev = alice.client.device_id().unwrap();
    server.invalidate_access_token(&alice_dev);
    server.push_override(
        "/v1/push-token",
        HttpResponse {
            status: 429,
            body: b"rate limited".to_vec(),
            retry_after: Some("0".to_owned()),
        },
    );
    alice
        .client
        .register_push_token("fcm_tok_1".to_owned())
        .await
        .unwrap();

    // Retry-After > 10s throws immediately without waiting
    server.push_override(
        "/v1/push-token",
        HttpResponse {
            status: 429,
            body: b"long wait".to_vec(),
            retry_after: Some("60".to_owned()),
        },
    );
    let rate_err = alice
        .client
        .register_push_token("fcm_tok_2".to_owned())
        .await
        .unwrap_err();
    assert!(matches!(rate_err, ObscuraError::Http { status: 429, .. }));

    // Malformed reset_account response preserves local data
    server.set_malformed_reset(true);
    assert!(
        alice
            .client
            .reset_account("alice".to_owned(), "pass123".to_owned())
            .await
            .is_err()
    );
    assert_eq!(alice.client.auth_state(), AuthState::Authenticated);
    assert!(!alice.client.get_messages().await.unwrap().is_empty());
    server.set_malformed_reset(false);

    // Rejected refresh signs out and transitions to LoggedOut
    server.set_reject_refresh(true);
    server.invalidate_access_token(&alice_dev);
    let auth_err = alice
        .client
        .register_push_token("fcm_tok_3".to_owned())
        .await
        .unwrap_err();
    assert_eq!(auth_err, ObscuraError::NotAuthenticated);
    assert_eq!(alice.client.auth_state(), AuthState::LoggedOut);

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn gateway_reconnect_and_push_drain_delivers_offline_messages() {
    let server = FakeServerTransport::default();
    let (alice, bob, _alice_uid, bob_uid) = setup_accepted_friends(&server, None, None).await;

    // Gateway text frame violation and server drop trigger reconnect
    let bob_dev = bob.client.device_id().unwrap();
    server.send_text_frame(&bob_dev, "unexpected text frame");
    wait_until(|| bob.client.connection_state() == ConnectionState::Reconnecting).await;
    bob.client.connect().await.unwrap();
    server.drop_websocket(&bob_dev);
    wait_until(|| bob.client.connection_state() == ConnectionState::Reconnecting).await;

    // process_pending_messages drains queued messages while offline
    bob.client.disconnect();
    alice
        .client
        .send_message(bob_uid, "While Bob offline".to_owned())
        .await
        .unwrap();
    let drained = bob.client.process_pending_messages(1_500).await.unwrap();
    assert!(drained >= 1);
    assert!(bob.client.get_messages().await.unwrap().iter().any(|m| {
        m.content
            == ConversationContent::Message {
                text: "While Bob offline".to_owned(),
            }
    }));
    assert!(
        bob.listener
            .models_received
            .lock()
            .unwrap()
            .contains(&EntryModel::DirectMessage)
    );
    assert!(bob.storage.load().unwrap().is_some());

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

#[test]
fn validate_username_checks_length_and_characters() {
    assert!(validate_username("alice_123").is_ok());
    assert!(validate_username("ab").is_err());
    assert!(validate_username("bad-name!").is_err());
}

#[test]
fn redact_ids_replaces_every_uuid_and_nothing_else() {
    let user = "0f8fad5b-d9cb-469f-a165-70867728950e";
    let device = "7C9E6679-7425-40DE-944B-E07FC1F90AE7";
    assert_eq!(
        redact_ids(&format!(
            "session with {device}.1 not found; from {user}: ok"
        )),
        "session with <id>.1 not found; from <id>: ok"
    );
    assert_eq!(redact_ids(&format!("{user}{user}")), "<id><id>");
    let near_misses =
        "0f8fad5b-d9cb-469f-a165-70867728950 / 0f8fad5bd9cb469fa16570867728950e / ünï";
    assert_eq!(redact_ids(near_misses), near_misses);
}

/// The debug log is user-visible and shareable, and logger lines reach the
/// system log: neither may name a user, device or envelope, even when the
/// failure text comes from libsignal or the host's transport.
#[tokio::test]
async fn receive_failures_never_log_user_device_or_envelope_ids() {
    let server = FakeServerTransport::default();
    let alice = make_client(&server, "Alice", None);
    let bob = make_client(&server, "Bob", None);
    alice
        .client
        .register("wren_quill".to_owned(), "pass123".to_owned())
        .await
        .unwrap();
    bob.client
        .register("osric_vale".to_owned(), "pass456".to_owned())
        .await
        .unwrap();
    alice.client.connect().await.unwrap();
    bob.client.connect().await.unwrap();
    let alice_uid = alice.client.user_id().unwrap();
    let alice_dev = alice.client.device_id().unwrap();
    let bob_uid = bob.client.user_id().unwrap();
    let bob_dev = bob.client.device_id().unwrap();

    alice
        .client
        .add_friend_by_code(bob.client.friend_code().unwrap())
        .await
        .unwrap();
    wait_until(|| {
        !futures::executor::block_on(bob.client.get_friends())
            .unwrap()
            .is_empty()
    })
    .await;
    bob.client.accept_friend(alice_uid.clone()).await.unwrap();
    wait_until(|| {
        futures::executor::block_on(alice.client.get_friends())
            .unwrap()
            .first()
            .is_some_and(|f| f.status == FriendStatus::Accepted)
    })
    .await;

    // Leave Bob's next message unacked in Alice's mailbox and replay it by hand.
    alice.client.disconnect();
    bob.client
        .send_message(alice_uid.clone(), "held for replay".to_owned())
        .await
        .unwrap();
    let envelope = server.state.lock().unwrap().devices[&alice_dev]
        .mailbox
        .last()
        .cloned()
        .expect("Bob's message waits in Alice's mailbox");
    let envelope_id = uuid_string(&envelope.id).unwrap();
    let stranger_uid = Uuid::new_v4().to_string();
    let unknown_dev = Uuid::new_v4().to_string();

    // Bob's device claimed by another user: the device directory rejects it.
    let mut claimed = envelope.clone();
    claimed.sender_user_id = uuid_to_bytes(&stranger_uid).unwrap();
    alice
        .client
        .receive_envelope_with_ack(claimed, |_| Ok(()))
        .await;

    // A device Alice has no session with: libsignal's error names its address.
    let mut sessionless = envelope.clone();
    sessionless.sender_device_id = uuid_to_bytes(&unknown_dev).unwrap();
    alice
        .client
        .receive_envelope_with_ack(sessionless, |_| Ok(()))
        .await;
    assert_eq!(alice.logger.decrypt_failures.lock().unwrap().len(), 2);

    // The real envelope decrypts, but the host's ack fails with text naming it.
    let ack_error = format!("socket closed before acking {envelope_id} for {alice_dev}");
    alice
        .client
        .receive_envelope_with_ack(envelope, |_| Err(ObscuraError::connection(ack_error)))
        .await;
    // An envelope still in flight at disconnect may also fail its ack.
    assert!(
        alice
            .logger
            .ack_failures
            .lock()
            .unwrap()
            .contains(&"socket closed before acking <id> for <id>".to_owned())
    );
    assert!(alice.client.get_messages().await.unwrap().iter().any(|m| {
        m.content
            == ConversationContent::Message {
                text: "held for replay".to_owned(),
            }
    }));

    let debug_log = alice.client.get_debug_log();
    let logger_lines = alice.logger.lines.lock().unwrap().clone();
    for needle in ["RECV decrypt failed", "RECV ack failed"] {
        assert!(
            debug_log.iter().any(|l| l.contains(needle)),
            "{needle} missing from {debug_log:#?}"
        );
    }
    assert!(
        debug_log.iter().any(|l| l.contains("<id>")),
        "the libsignal and transport errors carry ids to redact: {debug_log:#?}"
    );
    let identifiers = [
        alice_uid.as_str(),
        alice_dev.as_str(),
        bob_uid.as_str(),
        bob_dev.as_str(),
        stranger_uid.as_str(),
        unknown_dev.as_str(),
        envelope_id.as_str(),
        "wren_quill",
        "osric_vale",
    ];
    for line in debug_log.iter().chain(&logger_lines) {
        for id in identifiers {
            assert!(!line.contains(id), "{line:?} names {id}");
        }
    }
    assert!(!logger_lines.is_empty());

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

async fn registered(server: &FakeServerTransport, name: &str) -> ClientHarness {
    let harness = make_client(server, name, None);
    harness
        .client
        .register(name.to_lowercase(), "pass1234".to_owned())
        .await
        .unwrap();
    harness.client.connect().await.unwrap();
    harness
}

async fn befriend(requester: &ClientHarness, accepter: &ClientHarness) {
    requester
        .client
        .add_friend_by_code(accepter.client.friend_code().unwrap())
        .await
        .unwrap();
    wait_until(|| {
        !futures::executor::block_on(accepter.client.get_friends())
            .unwrap()
            .is_empty()
    })
    .await;
    accepter
        .client
        .accept_friend(requester.client.user_id().unwrap())
        .await
        .unwrap();
    wait_until(|| {
        futures::executor::block_on(requester.client.get_friends())
            .unwrap()
            .iter()
            .any(|f| f.status == FriendStatus::Accepted)
    })
    .await;
}

fn spawn_drain(client: &Arc<ObscuraClient>) -> tokio::task::JoinHandle<PushDrainOutcome> {
    let client = Arc::clone(client);
    tokio::spawn(async move { client.drain_for_push(1_500).await })
}

#[tokio::test]
async fn background_disconnects_and_foreground_reconnects() {
    let server = FakeServerTransport::default();
    let alice = registered(&server, "Alice").await;
    assert_eq!(alice.client.connection_state(), ConnectionState::Connected);

    alice.client.app_backgrounded();
    assert_eq!(
        alice.client.connection_state(),
        ConnectionState::Disconnected
    );

    alice.client.app_foregrounded();
    wait_until(|| alice.client.connection_state() == ConnectionState::Connected).await;

    // Backgrounding while the foreground connect is still opening cancels it.
    alice.client.app_backgrounded();
    alice.client.app_foregrounded();
    alice.client.app_backgrounded();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        alice.client.connection_state(),
        ConnectionState::Disconnected
    );

    alice.client.shutdown().await;
}

#[tokio::test]
async fn restore_connects_only_when_foregrounded() {
    let server = FakeServerTransport::default();
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("alice.db").to_string_lossy().into_owned();
    let storage = Arc::new(MemorySessionStorage::default());

    let first = open_client(
        &server,
        "Alice",
        None,
        Arc::clone(&storage),
        Some(db.clone()),
        Arc::new(wall_clock_ms),
    );
    first
        .client
        .register("alice".to_owned(), "pass1234".to_owned())
        .await
        .unwrap();
    first.client.shutdown().await;
    drop(first);

    let background = open_client(
        &server,
        "Alice",
        None,
        Arc::clone(&storage),
        Some(db.clone()),
        Arc::new(wall_clock_ms),
    );
    background.client.app_backgrounded();
    assert!(background.client.restore_persisted_session().await);
    assert_eq!(
        background.client.connection_state(),
        ConnectionState::Disconnected
    );
    assert!(
        !background
            .listener
            .conn_states
            .lock()
            .unwrap()
            .contains(&ConnectionState::Connecting),
        "a backgrounded restore must never open the socket"
    );
    background.client.app_foregrounded();
    wait_until(|| background.client.connection_state() == ConnectionState::Connected).await;
    background.client.shutdown().await;
    drop(background);

    let foreground = open_client(
        &server,
        "Alice",
        None,
        storage,
        Some(db),
        Arc::new(wall_clock_ms),
    );
    assert!(foreground.client.restore_persisted_session().await);
    assert_eq!(
        foreground.client.connection_state(),
        ConnectionState::Connected
    );
    foreground.client.shutdown().await;
}

#[tokio::test]
async fn push_drain_holds_the_socket_and_releases_it_when_backgrounded() {
    let server = FakeServerTransport::default();
    let alice = registered(&server, "Alice").await;
    let bob = registered(&server, "Bob").await;
    befriend(&alice, &bob).await;
    let bob_uid = bob.client.user_id().unwrap();

    // Backgrounded and idle: a drain connects, delivers, then lets go.
    bob.client.app_backgrounded();
    alice
        .client
        .send_message(bob_uid.clone(), "while away".to_owned())
        .await
        .unwrap();
    let outcome = bob.client.drain_for_push(1_500).await;
    assert!(outcome.processed >= 1);
    assert_eq!(outcome.notice, Some(GenericNotice::NewMessage));
    assert_eq!(bob.client.connection_state(), ConnectionState::Disconnected);

    // Backgrounding mid-drain keeps the socket until the drain ends, and
    // what arrives meanwhile is noticed.
    bob.client.app_foregrounded();
    wait_until(|| bob.client.connection_state() == ConnectionState::Connected).await;
    let drain = spawn_drain(&bob.client);
    tokio::time::sleep(Duration::from_millis(50)).await;
    bob.client.app_backgrounded();
    assert_eq!(bob.client.connection_state(), ConnectionState::Connected);
    alice
        .client
        .send_message(bob_uid.clone(), "during drain".to_owned())
        .await
        .unwrap();
    let outcome = drain.await.unwrap();
    assert_eq!(outcome.notice, Some(GenericNotice::NewMessage));
    assert_eq!(bob.client.connection_state(), ConnectionState::Disconnected);

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn foregrounding_during_a_drain_stays_connected_without_a_notice() {
    let server = FakeServerTransport::default();
    let alice = registered(&server, "Alice").await;
    let bob = registered(&server, "Bob").await;
    befriend(&alice, &bob).await;
    let bob_uid = bob.client.user_id().unwrap();

    bob.client.app_backgrounded();
    alice
        .client
        .send_message(bob_uid, "queued".to_owned())
        .await
        .unwrap();
    let drain = spawn_drain(&bob.client);
    wait_until(|| bob.client.connection_state() == ConnectionState::Connected).await;
    bob.client.app_foregrounded();
    let outcome = drain.await.unwrap();
    assert!(outcome.processed >= 1);
    assert_eq!(outcome.notice, None, "the user is already in the app");
    assert_eq!(bob.client.connection_state(), ConnectionState::Connected);

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn drain_notice_ranks_pix_over_message_over_friend_request() {
    let server = FakeServerTransport::default();
    let temp = tempfile::tempdir().unwrap();
    let alice = registered(&server, "Alice").await;
    let bob = registered(&server, "Bob").await;
    let carol = registered(&server, "Carol").await;
    let dave = registered(&server, "Dave").await;
    befriend(&alice, &bob).await;
    let bob_uid = bob.client.user_id().unwrap();
    let bob_code = bob.client.friend_code().unwrap();

    bob.client.app_backgrounded();

    carol
        .client
        .add_friend_by_code(bob_code.clone())
        .await
        .unwrap();
    let outcome = bob.client.drain_for_push(1_500).await;
    assert_eq!(outcome.notice, Some(GenericNotice::NewFriendRequest));

    dave.client.add_friend_by_code(bob_code).await.unwrap();
    alice
        .client
        .send_message(bob_uid.clone(), "hi".to_owned())
        .await
        .unwrap();
    let outcome = bob.client.drain_for_push(1_500).await;
    assert_eq!(outcome.notice, Some(GenericNotice::NewMessage));

    let photo = temp.path().join("pix.jpg");
    // SOI, one scan, EOI: the smallest JPEG the metadata stripper accepts.
    std::fs::write(
        &photo,
        b"\xff\xd8\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x12\x34\xff\xd9",
    )
    .unwrap();
    alice
        .client
        .send_capture(
            photo.to_string_lossy().into_owned(),
            MediaType::Photo,
            String::new(),
            None,
            5,
            vec![bob_uid.clone()],
            false,
        )
        .await
        .unwrap();
    alice
        .client
        .send_message(bob_uid, "after the pix".to_owned())
        .await
        .unwrap();
    let outcome = bob.client.drain_for_push(1_500).await;
    assert_eq!(outcome.notice, Some(GenericNotice::NewPix));

    // Nothing new: nothing to post.
    let outcome = bob.client.drain_for_push(1_500).await;
    assert_eq!(outcome.notice, None);
    assert_eq!(bob.client.connection_state(), ConnectionState::Disconnected);

    for c in [alice, bob, carol, dave] {
        c.client.shutdown().await;
    }
}

#[tokio::test]
async fn attachment_that_expires_during_download_leaves_no_cached_file() {
    use std::sync::atomic::{AtomicI64, Ordering};

    let server = FakeServerTransport::default();
    let temp = tempfile::tempdir().unwrap();
    let bob_cache = temp.path().join("bob_cache");

    // Bob's clock runs at real time plus an offset the server can move.
    let offset = Arc::new(AtomicI64::new(0));
    let bob_offset = Arc::clone(&offset);
    let alice = make_client(&server, "Alice", None);
    let bob = make_client_with_clock(
        &server,
        "Bob",
        Some(bob_cache.to_string_lossy().into_owned()),
        Arc::new(move || wall_clock_ms() + bob_offset.load(Ordering::SeqCst)),
    );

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
    let alice_uid = alice.client.user_id().unwrap();
    let bob_uid = bob.client.user_id().unwrap();

    alice
        .client
        .add_friend_by_code(bob.client.friend_code().unwrap())
        .await
        .unwrap();
    wait_until(|| {
        !futures::executor::block_on(bob.client.get_friends())
            .unwrap()
            .is_empty()
    })
    .await;
    bob.client.accept_friend(alice_uid).await.unwrap();
    wait_until(|| {
        futures::executor::block_on(alice.client.get_friends())
            .unwrap()
            .first()
            .is_some_and(|f| f.status == FriendStatus::Accepted)
    })
    .await;

    let src = temp.path().join("photo.jpg");
    std::fs::write(
        &src,
        b"\xff\xd8\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x12\x34\xff\xd9",
    )
    .unwrap();
    alice
        .client
        .send_capture(
            src.to_string_lossy().into_owned(),
            MediaType::Photo,
            String::new(),
            None,
            5,
            vec![bob_uid],
            false,
        )
        .await
        .unwrap();
    wait_until(|| {
        !futures::executor::block_on(bob.client.get_messages())
            .unwrap()
            .is_empty()
    })
    .await;
    let pix_id = bob.client.get_messages().await.unwrap()[0].id.clone();

    // While the server serves the download, Bob's clock passes the 30-day
    // limit, as if the sweep ran and purged this pix mid-download.
    let hook_offset = Arc::clone(&offset);
    server.state.lock().unwrap().on_attachment_get = Some(Arc::new(move || {
        hook_offset.store(31 * 24 * 60 * 60 * 1000, Ordering::SeqCst);
    }));

    let result = bob.client.download_attachment_to_cache(pix_id).await;
    assert!(
        result.is_err(),
        "an expired entry must not return a cached path"
    );
    let leftover: Vec<_> = std::fs::read_dir(&bob_cache)
        .map(|d| d.flatten().map(|e| e.file_name()).collect())
        .unwrap_or_default();
    assert!(
        leftover.is_empty(),
        "decrypted media left in the cache: {leftover:?}"
    );

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn sweep_retains_pending_media_purge_on_delete_failure_and_retries() {
    let server = FakeServerTransport::default();
    let temp = tempfile::tempdir().unwrap();
    let cache_dir = temp.path().join("cache");
    let alice = make_client(
        &server,
        "Alice",
        Some(cache_dir.to_string_lossy().into_owned()),
    );
    alice
        .client
        .register("alice".to_owned(), "pass123".to_owned())
        .await
        .unwrap();

    let src = temp.path().join("story.jpg");
    std::fs::write(
        &src,
        b"\xff\xd8\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x12\x34\xff\xd9",
    )
    .unwrap();

    for _ in 0..2 {
        alice
            .client
            .send_capture(
                src.to_string_lossy().into_owned(),
                MediaType::Photo,
                String::new(),
                None,
                5,
                vec![],
                true,
            )
            .await
            .unwrap();
    }

    let stories = alice.client.get_stories().await.unwrap();
    assert_eq!(stories.len(), 2);
    let first_path = std::path::PathBuf::from(
        alice
            .client
            .download_attachment_to_cache(stories[0].id.clone())
            .await
            .unwrap(),
    );
    let second_path = std::path::PathBuf::from(
        alice
            .client
            .download_attachment_to_cache(stories[1].id.clone())
            .await
            .unwrap(),
    );
    assert!(first_path.exists());
    assert!(second_path.exists());

    // Replace the first cached file with a directory so fs::remove_file fails
    // (even when running as root), simulating a transient filesystem error.
    std::fs::remove_file(&first_path).unwrap();
    std::fs::create_dir(&first_path).unwrap();

    let far_future = wall_clock_ms() + 31 * 24 * 60 * 60 * 1000;
    alice.client.sweep_expired_at(far_future).await.unwrap();

    // The second file must still be purged even though the first failed.
    assert!(
        !second_path.exists(),
        "sweep must continue purging remaining refs after one fails"
    );
    assert!(first_path.exists());

    // Clear the error condition by restoring a regular file at the first path.
    std::fs::remove_dir(&first_path).unwrap();
    std::fs::write(&first_path, b"retry-payload").unwrap();

    // The next sweep must retry the retained pending_media_purges entry.
    alice.client.sweep_expired_at(far_future + 1).await.unwrap();
    assert!(
        !first_path.exists(),
        "subsequent sweep must retry and delete the previously failed ref"
    );

    // Once purged, the pending marker is removed so a later sweep does not
    // touch a file at the same path.
    std::fs::write(&first_path, b"after-purge").unwrap();
    alice.client.sweep_expired_at(far_future + 2).await.unwrap();
    assert!(
        first_path.exists(),
        "pending_media_purges marker must be removed after a successful purge"
    );

    alice.client.shutdown().await;
}

#[tokio::test]
async fn peer_messages_set_silent_flag_by_payload() {
    let server = FakeServerTransport::default();
    let temp = tempfile::tempdir().unwrap();
    let alice = make_client(&server, "Alice", None);
    let bob = make_client(&server, "Bob", None);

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

    let alice_uid = alice.client.user_id().unwrap();
    let bob_uid = bob.client.user_id().unwrap();

    let take_requests = || std::mem::take(&mut server.state.lock().unwrap().sent_requests);

    // 1. FriendRequest to Bob -> silent: false.
    take_requests();
    alice
        .client
        .add_friend_by_code(bob.client.friend_code().unwrap())
        .await
        .unwrap();
    let reqs = take_requests();
    assert!(
        reqs.iter().any(|r| r.sender_user_id == alice_uid
            && r.recipient_user_ids == vec![bob_uid.clone()]
            && !r.silent),
        "FriendRequest to peer must have silent=false"
    );

    wait_until(|| {
        !futures::executor::block_on(bob.client.get_friends())
            .unwrap()
            .is_empty()
    })
    .await;

    // 2. FriendAccept to Alice -> silent: true.
    take_requests();
    bob.client.accept_friend(alice_uid.clone()).await.unwrap();
    let reqs = take_requests();
    assert!(!reqs.is_empty());
    assert!(
        reqs.iter().all(|r| r.silent),
        "FriendAccept and its FriendListSync must have silent=true"
    );

    wait_until(|| {
        futures::executor::block_on(alice.client.get_friends())
            .unwrap()
            .first()
            .is_some_and(|f| f.status == FriendStatus::Accepted)
    })
    .await;

    // 3. DirectMessage -> silent: false.
    take_requests();
    alice
        .client
        .send_message(bob_uid.clone(), "hello".to_owned())
        .await
        .unwrap();
    let reqs = take_requests();
    let peer_reqs: Vec<_> = reqs
        .iter()
        .filter(|r| r.recipient_user_ids.contains(&bob_uid))
        .collect();
    assert!(!peer_reqs.is_empty());
    assert!(
        peer_reqs.iter().all(|r| !r.silent),
        "DirectMessage to peer must have silent=false"
    );

    wait_until(|| {
        !futures::executor::block_on(bob.client.get_messages())
            .unwrap()
            .is_empty()
    })
    .await;

    // 4. Pix -> silent: false.
    let photo = temp.path().join("pix.jpg");
    std::fs::write(
        &photo,
        b"\xff\xd8\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x12\x34\xff\xd9",
    )
    .unwrap();
    take_requests();
    alice
        .client
        .send_capture(
            photo.to_string_lossy().into_owned(),
            MediaType::Photo,
            String::new(),
            None,
            5,
            vec![bob_uid.clone()],
            false,
        )
        .await
        .unwrap();
    let reqs = take_requests();
    let peer_reqs: Vec<_> = reqs
        .iter()
        .filter(|r| r.recipient_user_ids.contains(&bob_uid))
        .collect();
    assert!(!peer_reqs.is_empty());
    assert!(
        peer_reqs.iter().all(|r| !r.silent),
        "Pix to peer must have silent=false"
    );

    // 5. TypingSignal -> silent: true.
    take_requests();
    alice
        .client
        .send_typing(bob_uid.clone(), obscura_core::TypingState::Started)
        .await
        .unwrap();
    let reqs = take_requests();
    assert!(!reqs.is_empty());
    assert!(
        reqs.iter().all(|r| r.silent),
        "TypingSignal must have silent=true"
    );

    // 6. SeenReceipt -> silent: true.
    let dm_id = bob.client.get_messages().await.unwrap()[0].id.clone();
    take_requests();
    bob.client.mark_seen(dm_id).await.unwrap();
    let reqs = take_requests();
    assert!(!reqs.is_empty());
    assert!(
        reqs.iter().all(|r| r.silent),
        "SeenReceipt must have silent=true"
    );

    // 7. Story -> silent: true.
    take_requests();
    alice
        .client
        .send_capture(
            photo.to_string_lossy().into_owned(),
            MediaType::Photo,
            "story".to_owned(),
            None,
            5,
            vec![],
            true,
        )
        .await
        .unwrap();
    let reqs = take_requests();
    assert!(!reqs.is_empty());
    assert!(reqs.iter().all(|r| r.silent), "Story must have silent=true");

    // 8. Profile -> silent: true.
    take_requests();
    alice
        .client
        .update_profile("Alice".to_owned(), "Bio".to_owned())
        .await
        .unwrap();
    let reqs = take_requests();
    assert!(!reqs.is_empty());
    assert!(
        reqs.iter().all(|r| r.silent),
        "Profile update must have silent=true"
    );

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn self_sync_to_linked_device_is_always_silent() {
    let server = FakeServerTransport::default();
    let temp = tempfile::tempdir().unwrap();
    let alice = make_client(&server, "Alice", None);
    let bob = make_client(&server, "Bob", None);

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

    // Link a second device for Alice so self-sync actually delivers envelopes.
    let alice_ipad =
        link_secondary_device(&server, &alice, "alice", "pass123", "Alice iPad", None).await;

    let alice_uid = alice.client.user_id().unwrap();
    let bob_uid = bob.client.user_id().unwrap();

    let take_requests = || std::mem::take(&mut server.state.lock().unwrap().sent_requests);

    // 1. FriendRequest -> FriendListSync self-sync has silent: true.
    take_requests();
    alice
        .client
        .add_friend_by_code(bob.client.friend_code().unwrap())
        .await
        .unwrap();
    let reqs = take_requests();
    assert!(
        reqs.iter()
            .filter(|r| r.sender_user_id == alice_uid
                && r.recipient_user_ids == vec![alice_uid.clone()])
            .all(|r| r.silent),
        "FriendListSync self-sync must have silent=true"
    );

    wait_until(|| {
        !futures::executor::block_on(bob.client.get_friends())
            .unwrap()
            .is_empty()
    })
    .await;
    bob.client.accept_friend(alice_uid.clone()).await.unwrap();
    wait_until(|| {
        futures::executor::block_on(alice.client.get_friends())
            .unwrap()
            .first()
            .is_some_and(|f| f.status == FriendStatus::Accepted)
    })
    .await;

    // 2. DirectMessage -> peer request silent: false and excludes self; self-sync silent: true.
    take_requests();
    alice
        .client
        .send_message(bob_uid.clone(), "hello".to_owned())
        .await
        .unwrap();
    let reqs = take_requests();
    let peer_reqs: Vec<_> = reqs
        .iter()
        .filter(|r| r.recipient_user_ids.contains(&bob_uid))
        .collect();
    let self_reqs: Vec<_> = reqs
        .iter()
        .filter(|r| r.recipient_user_ids.contains(&alice_uid))
        .collect();
    assert!(!peer_reqs.is_empty());
    assert!(!self_reqs.is_empty());
    assert!(
        peer_reqs
            .iter()
            .all(|r| !r.silent && !r.recipient_user_ids.contains(&alice_uid)),
        "DirectMessage to peer must have silent=false and exclude self"
    );
    assert!(
        self_reqs.iter().all(|r| r.silent),
        "DirectMessage self-sync must have silent=true"
    );

    wait_until(|| {
        !futures::executor::block_on(bob.client.get_messages())
            .unwrap()
            .is_empty()
            && !futures::executor::block_on(alice_ipad.client.get_messages())
                .unwrap()
                .is_empty()
    })
    .await;

    // 3. Pix -> peer request silent: false and excludes self; self-sync silent: true.
    let photo = temp.path().join("pix.jpg");
    std::fs::write(
        &photo,
        b"\xff\xd8\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x12\x34\xff\xd9",
    )
    .unwrap();
    take_requests();
    alice
        .client
        .send_capture(
            photo.to_string_lossy().into_owned(),
            MediaType::Photo,
            String::new(),
            None,
            5,
            vec![bob_uid.clone()],
            false,
        )
        .await
        .unwrap();
    let reqs = take_requests();
    let peer_reqs: Vec<_> = reqs
        .iter()
        .filter(|r| r.recipient_user_ids.contains(&bob_uid))
        .collect();
    let self_reqs: Vec<_> = reqs
        .iter()
        .filter(|r| r.recipient_user_ids.contains(&alice_uid))
        .collect();
    assert!(!peer_reqs.is_empty());
    assert!(!self_reqs.is_empty());
    assert!(
        peer_reqs
            .iter()
            .all(|r| !r.silent && !r.recipient_user_ids.contains(&alice_uid)),
        "Pix to peer must have silent=false and exclude self"
    );
    assert!(
        self_reqs.iter().all(|r| r.silent),
        "Pix self-sync must have silent=true"
    );

    alice.client.shutdown().await;
    alice_ipad.client.shutdown().await;
    bob.client.shutdown().await;
}
