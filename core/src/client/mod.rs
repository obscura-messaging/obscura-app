use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rand::Rng;
use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::auth::{AuthManager, Credentials, TokenStatus};
use crate::crypto::prekeys;
use crate::error::ObscuraError;
use crate::lifecycle::{AppLifecycle, GenericNotice, PushDrainOutcome};
use crate::messaging::messenger::Messenger;
use crate::messaging::sender::{MessageSender, SendReport};
use crate::network::api::APIClient;
use crate::network::gateway::Gateway;
use crate::network::transport::{ClientEventListener, ObscuraLogger, SessionStorage, Transport};
use crate::proto::client::ClientMessage;
use crate::redact::{RedactingLogger, redact};
use crate::store::content_store;
use crate::store::device_store;
use crate::store::friend_store;
use crate::store::{DbHandle, EffectDispatcher, PostCommitEffect, identity_store};
use crate::types::{
    AuthState, CaptureResult, ConnectionState, ConversationItem, DeviceInfo, EntryModel, Friend,
    FriendStatus, LinkRequest, LoginScenario, MediaType, ObscuraClientConfig, ProfileItem,
    PushPlatform, StoryItem, SubmissionResult, TypingState,
};
use crate::wire::friend_code;
use crate::wire::typing::{TypingTracker, typing_conv_id};

mod friends;
mod linking;
mod media;
mod messaging;
mod receive;
mod session;

pub(crate) use linking::LinkTicket;
pub use media::AttachmentUpload;

use linking::LinkCoordinator;

const MESSAGE_RECEIVED_CAPACITY: usize = 100;
const DEBUG_LOG_SIZE: usize = 200;

#[derive(uniffi::Object)]
pub struct ObscuraClient {
    pub(crate) db: DbHandle,
    pub(crate) auth: Arc<AuthManager>,
    pub(crate) api: APIClient,
    pub(crate) gateway: Gateway,
    pub(crate) messenger: Messenger,
    pub(crate) sender: MessageSender,
    pub(crate) typing: TypingTracker,
    logger: Arc<dyn ObscuraLogger>,
    attachment_cache_dir: Option<PathBuf>,
    push_platform: PushPlatform,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    debug_log: Arc<Mutex<VecDeque<String>>>,
    entry_dispatcher_job: Mutex<Option<JoinHandle<()>>>,
    receive_job: Mutex<Option<JoinHandle<()>>>,
    prekey_sync_tx: mpsc::UnboundedSender<()>,
    prekey_sync_job: Mutex<Option<JoinHandle<()>>>,
    prekey_check_interval_ms: AtomicI64,
    prekey_sync_spacing_ms: AtomicI64,
    processed_envelopes_tx: watch::Sender<u64>,
    last_processed_at_ms: AtomicI64,
    drain_mutex: AsyncMutex<()>,
    restore_mutex: AsyncMutex<()>,
    lifecycle: Arc<AppLifecycle>,
    session_task_mutex: AsyncMutex<()>,
    link_coordinator: LinkCoordinator,
    shutdown_token: CancellationToken,
}

#[uniffi::export(async_runtime = "tokio")]
impl ObscuraClient {
    #[uniffi::constructor]
    pub fn open(
        config: ObscuraClientConfig,
        session_storage: Arc<dyn SessionStorage>,
        transport: Arc<dyn Transport>,
        logger: Arc<dyn ObscuraLogger>,
        listener: Arc<dyn ClientEventListener>,
    ) -> Result<Arc<Self>, ObscuraError> {
        Self::open_with_clock(
            config,
            session_storage,
            transport,
            logger,
            listener,
            Arc::new(crate::runtime::now_ms),
        )
    }

    pub fn auth_state(&self) -> AuthState {
        self.auth.auth_state()
    }

    pub fn connection_state(&self) -> ConnectionState {
        self.gateway.state()
    }

    pub fn user_id(&self) -> Option<String> {
        self.auth.credentials().map(|c| c.user_id)
    }

    pub fn username(&self) -> Option<String> {
        self.auth.credentials().map(|c| c.username)
    }

    pub fn device_id(&self) -> Option<String> {
        self.auth.device_id()
    }

    pub fn get_debug_log(&self) -> Vec<String> {
        self.debug_log
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub fn friend_code(&self) -> Result<String, ObscuraError> {
        let self_creds = self.auth.require_credentials()?;
        Ok(friend_code::encode(
            &self_creds.user_id,
            &self_creds.username,
        ))
    }

    /// Restores the stored session, then connects only if the app is
    /// foregrounded; a push drain in flight keeps the socket itself.
    pub async fn restore_persisted_session(&self) -> bool {
        self.restore_persisted_session_impl().await
    }

    /// The app became visible: connect if signed in.
    pub fn app_foregrounded(&self) {
        self.app_foregrounded_impl();
    }

    /// The app left the screen: disconnect unless a push drain holds the socket.
    pub fn app_backgrounded(&self) {
        self.app_backgrounded_impl();
    }

    /// Handles a push wake: waits for an in-flight restore, drains queued
    /// envelopes within `budget_ms` holding the socket open even if the app is
    /// backgrounded, then releases it if nothing else needs it. The outcome
    /// names the one generic notice, if any, the host should post.
    pub async fn drain_for_push(&self, budget_ms: i64) -> PushDrainOutcome {
        self.drain_for_push_impl(budget_ms).await
    }

    pub async fn register(&self, username: String, password: String) -> Result<(), ObscuraError> {
        self.auth.register(&username, &password).await
    }

    pub async fn login(
        &self,
        username: String,
        password: String,
    ) -> Result<LoginScenario, ObscuraError> {
        self.auth.login(&username, &password).await
    }

    pub async fn reset_account(
        &self,
        username: String,
        password: String,
    ) -> Result<(), ObscuraError> {
        self.auth
            .reset_account(&username, &password, || self.wipe_device_internal(false))
            .await
    }

    pub async fn logout(&self) -> Result<(), ObscuraError> {
        self.end_session(true).await
    }

    pub async fn wipe_device(&self) -> Result<(), ObscuraError> {
        self.wipe_device_internal(true).await
    }

    pub async fn shutdown(&self) {
        self.shutdown_impl().await;
    }

    pub async fn is_primary(&self) -> Result<bool, ObscuraError> {
        self.db
            .read(|conn| Ok(device_store::get_local(conn)?.is_some_and(|d| d.is_primary())))
            .await
    }

    pub async fn begin_link(
        &self,
        username: String,
        password: String,
        device_name: String,
    ) -> Result<Arc<LinkRequest>, ObscuraError> {
        self.begin_link_impl(username, password, device_name).await
    }

    pub async fn complete_link(&self, request: Arc<LinkRequest>) -> Result<(), ObscuraError> {
        self.complete_link_impl(request).await
    }

    pub async fn cancel_link(&self) {
        self.link_coordinator.cancel_and_wait().await;
    }

    pub async fn approve_link(&self, code: String) -> Result<(), ObscuraError> {
        self.approve_link_impl(code).await
    }

    pub async fn devices(&self) -> Result<Vec<DeviceInfo>, ObscuraError> {
        self.devices_impl().await
    }

    pub async fn unlink_device(&self, device_id: String) -> Result<(), ObscuraError> {
        self.unlink_device_impl(device_id).await
    }

    pub async fn connect(&self) -> Result<(), ObscuraError> {
        self.connect_impl().await
    }

    pub fn disconnect(&self) {
        self.gateway.disconnect();
        self.log("DISCONNECTED");
    }

    pub async fn register_push_token(&self, token: String) -> Result<(), ObscuraError> {
        self.require_fresh_token().await?;
        self.api
            .register_push_token(&token, self.push_platform)
            .await
    }

    pub async fn get_friends(&self) -> Result<Vec<Friend>, ObscuraError> {
        self.db.read(friend_store::get_all).await
    }

    pub async fn add_friend_by_code(&self, code: String) -> Result<(), ObscuraError> {
        self.require_primary().await?;
        let decoded = friend_code::decode(&code)?;
        self.befriend(&decoded.user_id, &decoded.username).await
    }

    pub async fn accept_friend(&self, user_id: String) -> Result<(), ObscuraError> {
        self.accept_friend_impl(user_id).await
    }

    pub async fn remove_friend(&self, user_id: String) -> Result<(), ObscuraError> {
        self.remove_friend_impl(user_id).await
    }

    /// The 60-digit safety number with friend `user_id`; both sides compute the same one.
    /// Fails with `InvalidArgument` until a session with any of their devices has been set up.
    pub async fn safety_number(&self, user_id: String) -> Result<String, ObscuraError> {
        self.safety_number_impl(user_id).await
    }

    /// Records that the user compared safety numbers with `user_id` and they matched. Verification
    /// is bound to the current identity key, so a later change makes it `ChangedSinceVerified`.
    pub async fn mark_verified(&self, user_id: String) -> Result<(), ObscuraError> {
        self.auth.require_credentials()?;
        self.update_identity(user_id, identity_store::mark_verified)
            .await
    }

    pub async fn clear_verified(&self, user_id: String) -> Result<(), ObscuraError> {
        self.auth.require_credentials()?;
        self.update_identity(user_id, identity_store::clear_verified)
            .await
    }

    /// Dismisses the notice that `user_id`'s identity key changed.
    pub async fn acknowledge_identity_change(&self, user_id: String) -> Result<(), ObscuraError> {
        self.auth.require_credentials()?;
        self.update_identity(user_id, identity_store::acknowledge_change)
            .await
    }

    pub async fn get_messages(&self) -> Result<Vec<ConversationItem>, ObscuraError> {
        self.db.read(content_store::get_messages).await
    }

    pub async fn send_message(
        &self,
        peer_user_id: String,
        content: String,
    ) -> Result<String, ObscuraError> {
        self.send_message_impl(peer_user_id, content).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn send_capture(
        &self,
        file_path: String,
        media_type: MediaType,
        caption: String,
        caption_meta: Option<String>,
        display_duration: i32,
        peer_user_ids: Vec<String>,
        to_story: bool,
    ) -> Result<CaptureResult, ObscuraError> {
        self.send_capture_impl(
            file_path,
            media_type,
            caption,
            caption_meta,
            display_duration,
            peer_user_ids,
            to_story,
        )
        .await
    }

    pub async fn download_attachment_to_cache(
        &self,
        entry_id: String,
    ) -> Result<String, ObscuraError> {
        self.download_attachment_to_cache_impl(entry_id).await
    }

    pub async fn mark_seen(&self, entry_id: String) -> Result<(), ObscuraError> {
        self.mark_seen_impl(entry_id).await
    }

    pub async fn get_stories(&self) -> Result<Vec<StoryItem>, ObscuraError> {
        let now = (self.clock)();
        self.db
            .read(move |conn| content_store::get_stories(conn, now))
            .await
    }

    pub async fn get_profiles(&self) -> Result<Vec<ProfileItem>, ObscuraError> {
        self.db.read(content_store::get_profiles).await
    }

    pub async fn update_profile(
        &self,
        display_name: String,
        bio: String,
    ) -> Result<(), ObscuraError> {
        self.update_profile_impl(display_name, bio).await
    }

    pub async fn flush_outbox(&self) -> Result<i32, ObscuraError> {
        self.flush_outbox_impl().await
    }

    pub async fn sweep_expired(&self) -> Result<Vec<EntryModel>, ObscuraError> {
        self.sweep_expired_at((self.clock)()).await
    }

    pub async fn send_typing(
        &self,
        peer_user_id: String,
        state: TypingState,
    ) -> Result<(), ObscuraError> {
        if peer_user_id.trim().is_empty() {
            return Err(ObscuraError::invalid_arg("peerUserId must not be blank"));
        }
        let self_creds = self.auth.require_credentials()?;
        let context_id = typing_conv_id(&self_creds.user_id, &peer_user_id);
        self.send_typing_in_context(&[peer_user_id], &context_id, state)
            .await
    }

    pub fn observe_peer_typing(&self, peer_user_id: String) -> Result<(), ObscuraError> {
        if peer_user_id.trim().is_empty() {
            return Err(ObscuraError::invalid_arg("peerUserId must not be blank"));
        }
        let self_creds = self.auth.require_credentials()?;
        let context_id = typing_conv_id(&self_creds.user_id, &peer_user_id);
        self.typing.observe_peer(&peer_user_id, &context_id);
        Ok(())
    }

    pub fn stop_observing_peer_typing(&self, peer_user_id: String) {
        self.typing.stop_observing_peer(&peer_user_id);
    }
}

impl Drop for ObscuraClient {
    fn drop(&mut self) {
        self.shutdown_token.cancel();
        self.link_coordinator.cancel_now();
        self.gateway.disconnect();
        self.auth.stop_background_tasks();
        self.typing.clear();
        if let Some(j) = self
            .receive_job
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            j.abort();
        }
        if let Some(j) = self
            .prekey_sync_job
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            j.abort();
        }
        if let Some(j) = self
            .entry_dispatcher_job
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            j.abort();
        }
        self.db.signal_shutdown();
    }
}

impl ObscuraClient {
    pub fn open_with_clock(
        config: ObscuraClientConfig,
        session_storage: Arc<dyn SessionStorage>,
        transport: Arc<dyn Transport>,
        logger: Arc<dyn ObscuraLogger>,
        listener: Arc<dyn ClientEventListener>,
        clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Result<Arc<Self>, ObscuraError> {
        config.validate()?;
        let logger = RedactingLogger::wrap(logger);

        let debug_log = Arc::new(Mutex::new(VecDeque::with_capacity(DEBUG_LOG_SIZE)));
        let entry_queue = Arc::new(Mutex::new(VecDeque::with_capacity(
            MESSAGE_RECEIVED_CAPACITY,
        )));
        let entry_notify = Arc::new(Notify::new());

        let debug_for_eff = Arc::clone(&debug_log);
        let logger_for_eff = Arc::clone(&logger);
        let listener_for_eff = Arc::clone(&listener);
        let clock_for_eff = Arc::clone(&clock);
        let queue_for_eff = Arc::clone(&entry_queue);
        let notify_for_eff = Arc::clone(&entry_notify);
        let lifecycle = Arc::new(AppLifecycle::default());
        let lifecycle_for_eff = Arc::clone(&lifecycle);
        let dispatcher: EffectDispatcher = Arc::new(move |effect| match effect {
            PostCommitEffect::IdentityChanged(_) => {
                append_log(
                    &debug_for_eff,
                    &logger_for_eff,
                    (clock_for_eff)(),
                    "IDENTITY changed for a peer; sessions with its devices dropped",
                );
                logger_for_eff.identity_changed();
                listener_for_eff.on_identity_changed();
            }
            PostCommitEffect::FriendsChanged => {
                listener_for_eff.on_friends_changed();
            }
            PostCommitEffect::FriendRequestReceived => {
                lifecycle_for_eff.update(|lc| lc.observe(GenericNotice::NewFriendRequest));
                listener_for_eff.on_friend_request_received();
            }
            PostCommitEffect::EntryInboxed(model) => {
                if let Some(notice) = GenericNotice::for_entry(model) {
                    lifecycle_for_eff.update(|lc| lc.observe(notice));
                }
                let mut q = queue_for_eff.lock().unwrap_or_else(|p| p.into_inner());
                if q.len() >= MESSAGE_RECEIVED_CAPACITY {
                    q.pop_front();
                }
                q.push_back(model);
                drop(q);
                notify_for_eff.notify_one();
            }
        });
        let db = DbHandle::open(
            config.database_path.as_deref(),
            &config.database_key,
            Some(dispatcher),
        )?;

        let listener_for_typing = Arc::clone(&listener);
        let typing = TypingTracker::with_listener(Arc::new(move |peer, is_typing| {
            listener_for_typing.on_peer_typing_changed(peer.to_owned(), is_typing);
        }));

        let listener_for_auth = Arc::clone(&listener);
        let (auth, (api, gateway)) = AuthManager::new(
            db.clone(),
            session_storage,
            config.device_name.clone(),
            Arc::clone(&logger),
            Arc::new(move |st| listener_for_auth.on_auth_state_changed(st)),
            Arc::clone(&clock),
            |weak_auth| {
                let weak_for_refresh = weak_auth.clone();
                let refresh_cb: crate::network::api::RefreshCallback = Arc::new(move || {
                    let w = weak_for_refresh.clone();
                    Box::pin(async move {
                        let Some(a) = w.upgrade() else {
                            return Ok(TokenStatus::Rejected);
                        };
                        a.refresh().await
                    })
                });
                let weak_for_token = weak_auth.clone();
                let token_cb: crate::network::api::TokenGetter = Arc::new(move || {
                    weak_for_token
                        .upgrade()
                        .and_then(|a| a.credentials().map(|c| c.token))
                });
                let api = APIClient::new(
                    &config.api_url,
                    Arc::clone(&transport),
                    refresh_cb,
                    token_cb,
                );

                let weak_for_gw = weak_auth.clone();
                let before_connect: crate::network::gateway::BeforeConnectFn =
                    Arc::new(move || {
                        let w = weak_for_gw.clone();
                        Box::pin(async move {
                            let a = w.upgrade().ok_or(ObscuraError::NotAuthenticated)?;
                            if a.ensure_fresh_token().await? == TokenStatus::Rejected {
                                return Err(ObscuraError::NotAuthenticated);
                            }
                            a.require_credentials()?;
                            Ok(())
                        })
                    });
                let listener_for_gw = Arc::clone(&listener);
                let debug_for_gw = Arc::clone(&debug_log);
                let logger_for_gw = Arc::clone(&logger);
                let clock_for_gw = Arc::clone(&clock);
                let gateway = Gateway::new(
                    api.clone(),
                    transport,
                    before_connect,
                    Arc::new(move |st| listener_for_gw.on_connection_state_changed(st)),
                    Arc::new(move |msg| {
                        append_log(&debug_for_gw, &logger_for_gw, (clock_for_gw)(), &msg);
                    }),
                );

                let gw_for_rejected = gateway.clone();
                let typing_for_rejected = typing.clone();
                let debug_for_rejected = Arc::clone(&debug_log);
                let logger_for_rejected = Arc::clone(&logger);
                let clock_for_rejected = Arc::clone(&clock);
                let on_rejected: crate::auth::OnRejectedFn = Arc::new(move || {
                    gw_for_rejected.disconnect();
                    typing_for_rejected.clear();
                    append_log(
                        &debug_for_rejected,
                        &logger_for_rejected,
                        (clock_for_rejected)(),
                        "SESSION ended",
                    );
                });

                (api.clone(), on_rejected, (api, gateway))
            },
        );

        let messenger = Messenger::new(db.clone(), api.clone(), Arc::clone(&auth));
        let sender = MessageSender::new(
            api.clone(),
            messenger.clone(),
            db.clone(),
            Arc::clone(&logger),
            Arc::clone(&auth),
        );

        let (prekey_sync_tx, mut prekey_sync_rx) = mpsc::unbounded_channel::<()>();
        let (processed_envelopes_tx, _) = watch::channel(0u64);

        let client = Arc::new(Self {
            db: db.clone(),
            auth: Arc::clone(&auth),
            api,
            gateway,
            messenger,
            sender,
            typing,
            logger: Arc::clone(&logger),
            attachment_cache_dir: config.attachment_cache_dir.map(PathBuf::from),
            push_platform: config.push_platform,
            clock: Arc::clone(&clock),
            debug_log: Arc::clone(&debug_log),
            entry_dispatcher_job: Mutex::new(None),
            receive_job: Mutex::new(None),
            prekey_sync_tx,
            prekey_sync_job: Mutex::new(None),
            prekey_check_interval_ms: AtomicI64::new(prekeys::CHECK_INTERVAL_MS as i64),
            prekey_sync_spacing_ms: AtomicI64::new(prekeys::SYNC_SPACING_MS as i64),
            processed_envelopes_tx,
            last_processed_at_ms: AtomicI64::new(0),
            drain_mutex: AsyncMutex::new(()),
            restore_mutex: AsyncMutex::new(()),
            lifecycle,
            session_task_mutex: AsyncMutex::new(()),
            link_coordinator: LinkCoordinator::default(),
            shutdown_token: CancellationToken::new(),
        });

        let queue_for_disp = Arc::clone(&entry_queue);
        let notify_for_disp = Arc::clone(&entry_notify);
        let listener_for_disp = Arc::clone(&listener);
        let disp_job = crate::runtime::spawn(async move {
            loop {
                let next = {
                    let mut q = queue_for_disp.lock().unwrap_or_else(|p| p.into_inner());
                    q.pop_front()
                };
                if let Some(model) = next {
                    listener_for_disp.on_message_received(model);
                } else {
                    notify_for_disp.notified().await;
                }
            }
        });
        *client
            .entry_dispatcher_job
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(disp_job);

        let weak_for_recv = Arc::downgrade(&client);
        let gw_for_recv = client.gateway.clone();
        let recv_job = crate::runtime::spawn(async move {
            loop {
                let env = gw_for_recv.next_envelope().await;
                let Some(c) = weak_for_recv.upgrade() else {
                    break;
                };
                c.receive_envelope(env).await;
            }
        });
        *client.receive_job.lock().unwrap_or_else(|p| p.into_inner()) = Some(recv_job);

        let weak_for_pk = Arc::downgrade(&client);
        let weak_for_pk_timer = Arc::downgrade(&client);
        let pk_job = crate::runtime::spawn(async move {
            let timer = crate::runtime::spawn(async move {
                loop {
                    let Some(c) = weak_for_pk_timer.upgrade() else {
                        break;
                    };
                    let interval = c.prekey_check_interval_ms.load(Ordering::SeqCst).max(1) as u64;
                    drop(c);
                    tokio::time::sleep(Duration::from_millis(interval)).await;
                    let Some(c) = weak_for_pk_timer.upgrade() else {
                        break;
                    };
                    c.request_prekey_sync();
                }
            });
            while prekey_sync_rx.recv().await.is_some() {
                while prekey_sync_rx.try_recv().is_ok() {}
                let Some(c) = weak_for_pk.upgrade() else {
                    break;
                };
                if c.auth.credentials().is_none() {
                    continue;
                }
                c.sync_prekeys().await;
                let spacing = c.prekey_sync_spacing_ms.load(Ordering::SeqCst).max(1) as u64;
                drop(c);
                tokio::time::sleep(Duration::from_millis(spacing)).await;
            }
            timer.abort();
        });
        *client
            .prekey_sync_job
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(pk_job);

        Ok(client)
    }

    pub(super) async fn require_fresh_token(&self) -> Result<Credentials, ObscuraError> {
        if self.auth.ensure_fresh_token().await? == TokenStatus::Rejected {
            return Err(ObscuraError::NotAuthenticated);
        }
        self.auth.require_credentials()
    }

    pub(super) async fn require_primary(&self) -> Result<Credentials, ObscuraError> {
        let creds = self.require_fresh_token().await?;
        if !self.is_primary().await? {
            return Err(ObscuraError::NotPrimary);
        }
        Ok(creds)
    }

    pub(super) async fn accepted_friend_ids(
        &self,
        self_user_id: &str,
    ) -> Result<HashSet<String>, ObscuraError> {
        let all = self.db.read(friend_store::get_all).await?;
        Ok(all
            .into_iter()
            .filter(|f| f.status == FriendStatus::Accepted && f.user_id != self_user_id)
            .map(|f| f.user_id)
            .collect())
    }

    pub(super) async fn send_to_peers_and_self(
        &self,
        self_user_id: &str,
        peers: &[String],
        message: &ClientMessage,
    ) -> SendReport {
        let peers = dedup_peers(peers, self_user_id);
        if crate::messaging::sender::is_silent(message) {
            let mut targets = peers;
            targets.push(self_user_id.to_owned());
            let results = self.sender.send(&targets, message).await;
            let (self_sync, recipients) =
                results.into_iter().partition(|r| r.user_id == self_user_id);
            SendReport {
                recipients,
                self_sync,
            }
        } else {
            let recipients = self.sender.send(&peers, message).await;
            let self_sync = self
                .sender
                .send_silent(&[self_user_id.to_owned()], message)
                .await;
            SendReport {
                recipients,
                self_sync,
            }
        }
    }

    pub fn log(&self, message: impl AsRef<str>) {
        append_log(
            &self.debug_log,
            &self.logger,
            (self.clock)(),
            message.as_ref(),
        );
    }
}

pub(super) fn dedup_peers(peers: &[String], self_user_id: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    peers
        .iter()
        .filter(|p| p.as_str() != self_user_id && seen.insert(p.as_str()))
        .cloned()
        .collect()
}

pub(super) fn send_failed(model: EntryModel, report: &SendReport) -> ObscuraError {
    let reasons: Vec<String> = report
        .recipients
        .iter()
        .map(SubmissionResult::failure_reason)
        .collect();
    if reasons.is_empty() {
        ObscuraError::send_failed(format!("{} reached none of its recipients", model.as_str()))
    } else {
        ObscuraError::send_failed(format!(
            "{} reached none of its recipients: {}",
            model.as_str(),
            reasons.join("; ")
        ))
    }
}

pub(super) fn generate_entry_id(prefix: &str, now_ms: i64) -> String {
    let mut val: u64 = rand::rng().random();
    const BASE36: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut chars = ['0'; 8];
    for c in chars.iter_mut().rev() {
        *c = BASE36[(val % 36) as usize] as char;
        val /= 36;
    }
    let token: String = chars.iter().collect();
    format!("{prefix}_{now_ms}_{token}")
}

pub(super) fn append_log(
    debug_log: &Mutex<VecDeque<String>>,
    logger: &Arc<dyn ObscuraLogger>,
    now_ms: i64,
    message: &str,
) {
    let message = redact(message);
    let total_millis = now_ms.rem_euclid(86_400_000);
    let hours = total_millis / 3_600_000;
    let minutes = (total_millis % 3_600_000) / 60_000;
    let seconds = (total_millis % 60_000) / 1_000;
    let millis = total_millis % 1_000;
    let line = format!("[{hours:02}:{minutes:02}:{seconds:02}.{millis:03}] {message}");
    {
        let mut log = debug_log.lock().unwrap_or_else(|p| p.into_inner());
        if log.len() >= DEBUG_LOG_SIZE {
            log.pop_back();
        }
        log.push_front(line);
    }
    logger.log(message);
}
