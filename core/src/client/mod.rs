use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::AtomicI64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rand::Rng;
use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::auth::{AuthManager, Credentials, TokenStatus};
use crate::crypto::prekeys;
use crate::error::ObscuraError;
use crate::lifecycle::AppLifecycle;
use crate::log::Log;
use crate::messaging::messenger::Messenger;
use crate::messaging::sender::MessageSender;
use crate::network::api::APIClient;
use crate::network::gateway::Gateway;
use crate::network::transport::{ClientEventListener, ObscuraLogger, SessionStorage, Transport};
use crate::runtime::Clock;
use crate::store::device_store;
use crate::store::outbox::Lane;
use crate::store::{DbHandle, EffectDispatcher, PostCommitEffect};
use crate::types::{AuthState, ConnectionState, ContentKind, ObscuraClientConfig, PushPlatform};
use crate::wire::typing::TypingTracker;

mod delivery;
mod friends;
mod interruptible;
mod linking;
mod media;
mod messaging;
mod receive;
mod session;

pub use linking::LinkRequest;

use delivery::Delivery;
use interruptible::Interruptible;
use linking::LinkCoordinator;

const SWEEP_INTERVAL: Duration = Duration::from_secs(30);

/// Queued by an effect for the platform, which must not be called from inside the operation that
/// caused it. Events carry no content, so one that is already waiting covers a repeat.
#[derive(Clone, Copy, PartialEq)]
enum ListenerEvent {
    IdentityChanged,
    FriendsChanged,
    FriendRequestReceived,
    ContentReceived(ContentKind),
    DeliveryChanged(ContentKind),
    ContentErased(ContentKind),
}

#[derive(uniffi::Object)]
pub struct ObscuraClient {
    pub(crate) db: DbHandle,
    pub(crate) auth: Arc<AuthManager>,
    pub(crate) api: APIClient,
    pub(crate) gateway: Gateway,
    pub(crate) messenger: Messenger,
    pub(crate) sender: MessageSender,
    pub(crate) typing: TypingTracker,
    log: Log,
    attachment_cache_dir: Option<PathBuf>,
    push_platform: PushPlatform,
    clock: Clock,
    delivery: Arc<Delivery>,
    prekey_sync: Interruptible,
    jobs: Mutex<Vec<JoinHandle<()>>>,
    prekey_sync_tx: mpsc::UnboundedSender<()>,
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
        self.log.recent()
    }

    pub async fn is_primary(&self) -> Result<bool, ObscuraError> {
        self.db
            .read(|conn| Ok(device_store::get_local(conn)?.is_some_and(|d| d.is_primary())))
            .await
    }
}

impl Drop for ObscuraClient {
    fn drop(&mut self) {
        self.shutdown_token.cancel();
        self.link_coordinator.cancel_now();
        self.gateway.disconnect();
        self.auth.stop_background_tasks();
        self.typing.clear();
        for job in self.take_jobs() {
            job.abort();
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
        clock: Clock,
    ) -> Result<Arc<Self>, ObscuraError> {
        config.validate()?;
        let log = Log::new(logger, Arc::clone(&clock));
        let delivery = Arc::new(Delivery::default());
        let events = Arc::new(Mutex::new(VecDeque::new()));
        let event_queued = Arc::new(Notify::new());

        let lifecycle = Arc::new(AppLifecycle::default());
        let lifecycle_for_eff = Arc::clone(&lifecycle);
        let delivery_for_eff = Arc::clone(&delivery);
        let events_for_eff = Arc::clone(&events);
        let queued_for_eff = Arc::clone(&event_queued);
        let queue = move |event| {
            let mut waiting = events_for_eff.lock().unwrap_or_else(|p| p.into_inner());
            if !waiting.contains(&event) {
                waiting.push_back(event);
            }
            drop(waiting);
            queued_for_eff.notify_one();
        };
        let dispatcher: EffectDispatcher = Arc::new(move |effect| match effect {
            PostCommitEffect::IdentityChanged(_) => queue(ListenerEvent::IdentityChanged),
            PostCommitEffect::FriendsChanged => queue(ListenerEvent::FriendsChanged),
            PostCommitEffect::FriendRequestReceived => queue(ListenerEvent::FriendRequestReceived),
            PostCommitEffect::ContentReceived(kind) => queue(ListenerEvent::ContentReceived(kind)),
            PostCommitEffect::ContentErased(kind) => queue(ListenerEvent::ContentErased(kind)),
            PostCommitEffect::Notice(notice) => {
                lifecycle_for_eff.update(|lc| lc.observe(notice));
            }
            PostCommitEffect::DeliveryChanged(kind) => queue(ListenerEvent::DeliveryChanged(kind)),
            PostCommitEffect::DeliveryOwed(lane) => delivery_for_eff.wake(lane),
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
            Arc::clone(log.host()),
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
                let delivery_for_gw = Arc::clone(&delivery);
                let log_for_gw = log.clone();
                let gateway = Gateway::new(
                    api.clone(),
                    transport,
                    before_connect,
                    Arc::new(move |st| {
                        if st == ConnectionState::Connected {
                            delivery_for_gw.wake(Lane::Server);
                            delivery_for_gw.wake(Lane::Devices);
                        }
                        listener_for_gw.on_connection_state_changed(st);
                    }),
                    Arc::new(move |msg| log_for_gw.write(msg)),
                );

                let gw_for_rejected = gateway.clone();
                let typing_for_rejected = typing.clone();
                let log_for_rejected = log.clone();
                let on_rejected: crate::auth::OnRejectedFn = Arc::new(move || {
                    gw_for_rejected.disconnect();
                    typing_for_rejected.clear();
                    log_for_rejected.write("SESSION ended");
                });

                (api.clone(), on_rejected, (api, gateway))
            },
        );

        let messenger = Messenger::new(db.clone(), Arc::clone(&auth));
        let sender = MessageSender::new(
            api.clone(),
            messenger.clone(),
            db.clone(),
            Arc::clone(log.host()),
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
            log: log.clone(),
            attachment_cache_dir: config.attachment_cache_dir.map(PathBuf::from),
            push_platform: config.push_platform,
            clock: Arc::clone(&clock),
            delivery: Arc::clone(&delivery),
            prekey_sync: Interruptible::default(),
            jobs: Mutex::default(),
            prekey_sync_tx,
            processed_envelopes_tx,
            last_processed_at_ms: AtomicI64::new(0),
            drain_mutex: AsyncMutex::new(()),
            restore_mutex: AsyncMutex::new(()),
            lifecycle,
            session_task_mutex: AsyncMutex::new(()),
            link_coordinator: LinkCoordinator::default(),
            shutdown_token: CancellationToken::new(),
        });

        let listener_for_disp = Arc::clone(&listener);
        let disp_job = crate::runtime::spawn(async move {
            loop {
                let next = events.lock().unwrap_or_else(|p| p.into_inner()).pop_front();
                match next {
                    Some(ListenerEvent::IdentityChanged) => {
                        log.write("IDENTITY changed for a peer; sessions with its devices dropped");
                        log.host().identity_changed();
                        listener_for_disp.on_identity_changed();
                    }
                    Some(ListenerEvent::FriendsChanged) => listener_for_disp.on_friends_changed(),
                    Some(ListenerEvent::FriendRequestReceived) => {
                        listener_for_disp.on_friend_request_received();
                    }
                    Some(ListenerEvent::ContentReceived(kind)) => {
                        listener_for_disp.on_content_received(kind);
                    }
                    Some(ListenerEvent::DeliveryChanged(kind)) => {
                        listener_for_disp.on_delivery_changed(kind);
                    }
                    Some(ListenerEvent::ContentErased(kind)) => {
                        listener_for_disp.on_content_erased(kind);
                    }
                    None => event_queued.notified().await,
                }
            }
        });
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
        let weak_for_pk = Arc::downgrade(&client);
        let weak_for_pk_timer = Arc::downgrade(&client);
        let pk_job = crate::runtime::spawn(async move {
            let timer = crate::runtime::spawn(async move {
                loop {
                    tokio::time::sleep(prekeys::CHECK_INTERVAL).await;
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
                drop(c);
                tokio::time::sleep(prekeys::SYNC_SPACING).await;
            }
            timer.abort();
        });
        let weak_for_sweep = Arc::downgrade(&client);
        let sweep_job = crate::runtime::spawn(async move {
            while let Some(c) = weak_for_sweep.upgrade() {
                c.sweep_expired().await;
                drop(c);
                tokio::time::sleep(SWEEP_INTERVAL).await;
            }
        });
        let [device_job, server_job] = [Lane::Devices, Lane::Server]
            .map(|lane| Arc::clone(&delivery).spawn_worker(lane, Arc::downgrade(&client)));
        *client.jobs.lock().unwrap_or_else(|p| p.into_inner()) = vec![
            disp_job, recv_job, pk_job, sweep_job, device_job, server_job,
        ];

        Ok(client)
    }

    pub(super) async fn require_fresh_token(&self) -> Result<Credentials, ObscuraError> {
        if self.auth.ensure_fresh_token().await? == TokenStatus::Rejected {
            return Err(ObscuraError::NotAuthenticated);
        }
        self.auth.require_credentials()
    }

    pub(super) async fn require_primary(&self) -> Result<Credentials, ObscuraError> {
        let creds = self.auth.require_credentials()?;
        if !self.is_primary().await? {
            return Err(ObscuraError::NotPrimary);
        }
        Ok(creds)
    }

    pub(super) fn take_jobs(&self) -> Vec<JoinHandle<()>> {
        std::mem::take(&mut *self.jobs.lock().unwrap_or_else(|p| p.into_inner()))
    }

    pub fn log(&self, message: impl AsRef<str>) {
        self.log.write(message);
    }
}

pub(super) fn generate_wire_id(prefix: &str, now_ms: i64) -> String {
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
