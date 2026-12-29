use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use libsignal_protocol::IdentityKeyPair;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::crypto::prekeys::{self, ProvisioningKeys};
use crate::error::ObscuraError;
use crate::network::auth_api::{AuthApi, AuthResponse, LinkSession};
use crate::network::transport::{ObscuraLogger, PersistedSession, SessionStorage};
use crate::runtime::Clock;
use crate::store::device_store::{self, LocalDevice};
use crate::store::signal_store::SignalStore;
use crate::store::{DbContext, DbHandle};
use crate::types::{AuthState, LoginScenario};
use crate::wire::uuid_codec::is_uuid;

pub const FRESHNESS_MARGIN_S: i64 = 60;
pub const MIN_REFRESH_DELAY_MS: u64 = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenStatus {
    Fresh,
    Rejected,
    Unavailable,
}

pub type Credentials = PersistedSession;

impl Credentials {
    pub fn into_valid(self) -> Option<Self> {
        if self.token.trim().is_empty()
            || self.refresh_token.trim().is_empty()
            || self.expires_at <= 0
            || !is_uuid(&self.user_id)
            || !is_uuid(&self.device_id)
            || self.username.trim().is_empty()
        {
            return None;
        }
        Some(self)
    }
}

#[derive(Clone)]
struct CachedLinkSession {
    username: String,
    password: String,
    session: LinkSession,
}

type RefreshResult = Result<TokenStatus, ObscuraError>;

struct InFlightRefresh {
    rx: watch::Receiver<Option<RefreshResult>>,
    handle: JoinHandle<()>,
}

struct ActiveSession {
    credentials: Credentials,
    refresh_loop: JoinHandle<()>,
    refresh_failures: u32,
    refresh_in_flight: Option<InFlightRefresh>,
}

impl ActiveSession {
    fn abort_tasks(&mut self) {
        self.refresh_loop.abort();
        if let Some(inflight) = self.refresh_in_flight.take() {
            inflight.handle.abort();
        }
    }
}

impl Drop for ActiveSession {
    fn drop(&mut self) {
        self.abort_tasks();
    }
}

enum SessionPhase {
    LoggedOut {
        pending_link: Option<CachedLinkSession>,
    },
    Provisioning(ActiveSession),
    Authenticated(ActiveSession),
}

impl SessionPhase {
    fn auth_state(&self) -> AuthState {
        match self {
            SessionPhase::Authenticated(_) => AuthState::Authenticated,
            SessionPhase::LoggedOut { .. } | SessionPhase::Provisioning(_) => AuthState::LoggedOut,
        }
    }

    fn session(&self) -> Option<&ActiveSession> {
        match self {
            SessionPhase::LoggedOut { .. } => None,
            SessionPhase::Provisioning(s) | SessionPhase::Authenticated(s) => Some(s),
        }
    }

    fn session_mut(&mut self) -> Option<&mut ActiveSession> {
        match self {
            SessionPhase::LoggedOut { .. } => None,
            SessionPhase::Provisioning(s) | SessionPhase::Authenticated(s) => Some(s),
        }
    }

    fn credentials(&self) -> Option<&Credentials> {
        self.session().map(|s| &s.credentials)
    }
}

struct AuthInnerState {
    phase: SessionPhase,
    generation: u64,
}

pub type AuthStateChangedFn = Arc<dyn Fn(AuthState) + Send + Sync>;

pub struct AuthManager {
    db: DbHandle,
    storage: Arc<dyn SessionStorage>,
    device_name: String,
    logger: Arc<dyn ObscuraLogger>,
    on_auth_state_changed: AuthStateChangedFn,
    on_rejected: OnceLock<Box<dyn Fn() + Send + Sync>>,
    api: AuthApi,
    clock: Clock,
    state: Mutex<AuthInnerState>,
}

impl AuthManager {
    pub fn new(
        db: DbHandle,
        storage: Arc<dyn SessionStorage>,
        device_name: String,
        logger: Arc<dyn ObscuraLogger>,
        on_auth_state_changed: AuthStateChangedFn,
        clock: Clock,
        api: AuthApi,
    ) -> Arc<Self> {
        Arc::new(Self {
            db,
            storage,
            device_name,
            logger,
            on_auth_state_changed,
            on_rejected: OnceLock::new(),
            api,
            clock,
            state: Mutex::new(AuthInnerState {
                phase: SessionPhase::LoggedOut { pending_link: None },
                generation: 0,
            }),
        })
    }

    /// Runs `f` when the server ends the session. Set once, by what is built on this session.
    pub fn on_rejected(&self, f: impl Fn() + Send + Sync + 'static) {
        assert!(self.on_rejected.set(Box::new(f)).is_ok(), "already set");
    }

    pub fn api(&self) -> &AuthApi {
        &self.api
    }

    pub fn auth_state(&self) -> AuthState {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .phase
            .auth_state()
    }

    pub fn generation(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .generation
    }

    pub fn credentials(&self) -> Option<Credentials> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .phase
            .credentials()
            .cloned()
    }

    pub fn device_id(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .phase
            .credentials()
            .map(|c| c.device_id.clone())
    }

    pub fn require_credentials(&self) -> Result<Credentials, ObscuraError> {
        self.credentials().ok_or(ObscuraError::NotAuthenticated)
    }

    pub async fn register(
        self: &Arc<Self>,
        username: &str,
        password: &str,
    ) -> Result<(), ObscuraError> {
        validate_login(username, password)?;
        self.require_unprovisioned().await?;
        let keys = self.new_identity_keys().await?;
        let device_keys = keys.to_device_keys()?;
        let response = self
            .api()
            .register_user(username, password, &self.device_name, &device_keys)
            .await
            .map_err(|e| match e {
                ObscuraError::Http { status: 409, .. } => {
                    ObscuraError::invalid_arg("That username is taken")
                }
                e => e,
            })?;
        self.start_primary(response, username, keys).await
    }

    pub async fn reset_account<F, Fut>(
        self: &Arc<Self>,
        username: &str,
        password: &str,
        before_install: F,
    ) -> Result<(), ObscuraError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<(), ObscuraError>>,
    {
        validate_login(username, password)?;
        let keys = self.new_identity_keys().await?;
        let device_keys = keys.to_device_keys()?;
        let response = self
            .api()
            .reset_account(username, password, &self.device_name, &device_keys)
            .await?;
        before_install().await?;
        self.start_primary(response, username, keys).await
    }

    pub async fn take_or_create_link_session(
        &self,
        username: &str,
        password: &str,
    ) -> Result<LinkSession, ObscuraError> {
        validate_login(username, password)?;
        self.require_unprovisioned().await?;
        let now_s = (self.clock)() / 1000;
        {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if let SessionPhase::LoggedOut {
                ref mut pending_link,
            } = st.phase
                && let Some(cached) = pending_link.take()
                && cached.username == username
                && cached.password == password
                && cached.session.expires_at > now_s + 30
            {
                return Ok(cached.session);
            }
        }
        self.api().create_link_session(username, password).await
    }

    pub async fn login(
        self: &Arc<Self>,
        username: &str,
        password: &str,
    ) -> Result<LoginScenario, ObscuraError> {
        validate_login(username, password)?;
        let (local_device_id, has_identity) = self
            .db
            .read(|conn| {
                Ok((
                    device_store::get_local(conn)?.map(|d| d.device_id),
                    SignalStore::has_identity(conn)?,
                ))
            })
            .await?;

        let Some(local_device_id) = local_device_id else {
            let session = match self.api().create_link_session(username, password).await {
                Ok(s) => s,
                Err(ObscuraError::Http {
                    status: 401 | 403, ..
                }) => return Ok(LoginScenario::InvalidCredentials),
                Err(e) => return Err(e),
            };
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.phase = SessionPhase::LoggedOut {
                pending_link: Some(CachedLinkSession {
                    username: username.to_owned(),
                    password: password.to_owned(),
                    session,
                }),
            };
            return Ok(LoginScenario::LinkRequired);
        };

        let response = match self.api().login(username, password, &local_device_id).await {
            Ok(r) => r,
            Err(ObscuraError::Http {
                status: 401 | 403, ..
            }) => return Ok(LoginScenario::InvalidCredentials),
            Err(ObscuraError::Http { status: 409, .. }) => {
                return Ok(LoginScenario::DeviceMismatch);
            }
            Err(e) => return Err(e),
        };

        if response.device_id != local_device_id || !has_identity {
            return Ok(LoginScenario::DeviceMismatch);
        }

        self.start(
            Credentials {
                token: response.token,
                refresh_token: response.refresh_token,
                expires_at: response.expires_at,
                user_id: response.user_id,
                device_id: local_device_id,
                username: username.to_owned(),
            },
            SessionPhase::Authenticated,
        )?;
        Ok(LoginScenario::ExistingDevice)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn provision_linked<F>(
        self: &Arc<Self>,
        expected_user_id: &str,
        primary_device_id: &str,
        username: &str,
        name: &str,
        keys: ProvisioningKeys,
        link_session_id: &str,
        persist: F,
    ) -> Result<(), ObscuraError>
    where
        F: FnOnce(&mut DbContext<'_>) -> Result<(), ObscuraError> + Send + 'static,
    {
        self.require_unprovisioned().await?;
        let device_keys = keys.to_device_keys()?;
        let response = self
            .api()
            .provision_device(name, &device_keys, link_session_id)
            .await?;
        if response.user_id != expected_user_id {
            return Err(ObscuraError::protocol(
                "Provisioning returned another account",
            ));
        }
        let credentials = self
            .install(response, username, keys, primary_device_id, persist)
            .await?;
        self.start(credentials, SessionPhase::Provisioning)
    }

    async fn start_primary(
        self: &Arc<Self>,
        response: AuthResponse,
        username: &str,
        keys: ProvisioningKeys,
    ) -> Result<(), ObscuraError> {
        let device_id = response.device_id.clone();
        let credentials = self
            .install(response, username, keys, &device_id, |_| Ok(()))
            .await?;
        self.start(credentials, SessionPhase::Authenticated)
    }

    pub fn publish_authenticated(&self) {
        let notify = {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            match std::mem::replace(
                &mut st.phase,
                SessionPhase::LoggedOut { pending_link: None },
            ) {
                SessionPhase::Provisioning(session) => {
                    st.phase = SessionPhase::Authenticated(session);
                    true
                }
                other => {
                    st.phase = other;
                    false
                }
            }
        };
        if notify {
            (self.on_auth_state_changed)(AuthState::Authenticated);
        }
    }

    async fn install<F>(
        &self,
        response: AuthResponse,
        username: &str,
        keys: ProvisioningKeys,
        primary_device_id: &str,
        persist: F,
    ) -> Result<Credentials, ObscuraError>
    where
        F: FnOnce(&mut DbContext<'_>) -> Result<(), ObscuraError> + Send + 'static,
    {
        let user_id = response.user_id.clone();
        let device_id = response.device_id.clone();
        let primary_id = primary_device_id.to_owned();
        self.db
            .write_tx(move |ctx| {
                prekeys::install(ctx.conn, &keys)?;
                device_store::store_local(
                    ctx.conn,
                    &user_id,
                    &LocalDevice {
                        device_id,
                        primary_device_id: primary_id,
                    },
                )?;
                persist(ctx)
            })
            .await?;

        Ok(Credentials {
            token: response.token,
            refresh_token: response.refresh_token,
            expires_at: response.expires_at,
            user_id: response.user_id,
            device_id: response.device_id,
            username: username.to_owned(),
        })
    }

    async fn new_identity_keys(&self) -> Result<ProvisioningKeys, ObscuraError> {
        let now = (self.clock)();
        crate::runtime::spawn_blocking(move || {
            let identity = IdentityKeyPair::generate(&mut rand::rng());
            prekeys::generate_provisioning_keys_sync(identity, now)
        })
        .await
        .map_err(|e| ObscuraError::storage(format!("Identity key generation failed: {e}")))?
    }

    pub async fn restore(self: &Arc<Self>) -> Result<bool, ObscuraError> {
        let loaded = {
            let _st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            self.stored("load", || self.storage.load())?
        };
        let stored = loaded.and_then(Credentials::into_valid);
        let (local_device_id, has_identity) = self
            .db
            .read(|conn| {
                Ok((
                    device_store::get_local(conn)?.map(|d| d.device_id),
                    SignalStore::has_identity(conn)?,
                ))
            })
            .await?;

        let Some(stored) = stored else {
            let _st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            self.stored("clear", || self.storage.clear())?;
            return Ok(false);
        };
        if !has_identity || local_device_id.as_deref() != Some(stored.device_id.as_str()) {
            let _st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            self.stored("clear", || self.storage.clear())?;
            return Ok(false);
        }

        self.start(stored, SessionPhase::Authenticated)?;
        Ok(self.ensure_fresh_token().await? != TokenStatus::Rejected)
    }

    pub async fn revoke(&self, current: &Credentials) {
        if let Err(e) = self.api().logout(&current.token).await {
            self.logger
                .log(format!("logout: refresh token not revoked: {e}"));
        }
    }

    pub fn end(&self) -> Result<Option<Credentials>, ObscuraError> {
        self.end_session(None)
    }

    /// With `rejected`, only if that session is still the current one. The refresh that calls this
    /// is that session's own, so it must not be aborted with it.
    fn end_session(
        &self,
        rejected: Option<(&Credentials, u64)>,
    ) -> Result<Option<Credentials>, ObscuraError> {
        let (previous, notify) = {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if let Some((credentials, generation)) = rejected
                && (st.phase.credentials() != Some(credentials) || st.generation != generation)
            {
                return Ok(None);
            }
            let notify = st.phase.auth_state() != AuthState::LoggedOut;
            let previous = match std::mem::replace(
                &mut st.phase,
                SessionPhase::LoggedOut { pending_link: None },
            ) {
                SessionPhase::LoggedOut { .. } => None,
                SessionPhase::Provisioning(mut session)
                | SessionPhase::Authenticated(mut session) => {
                    if rejected.is_some() {
                        let _ = session.refresh_in_flight.take();
                    }
                    Some(session.credentials.clone())
                }
            };
            st.generation += 1;
            let clear_res = self.stored("clear", || self.storage.clear());
            if let Err(e) = clear_res {
                if notify {
                    drop(st);
                    (self.on_auth_state_changed)(AuthState::LoggedOut);
                }
                return Err(e);
            }
            (previous, notify)
        };
        if notify {
            (self.on_auth_state_changed)(AuthState::LoggedOut);
        }
        Ok(previous)
    }

    pub async fn ensure_fresh_token(self: &Arc<Self>) -> Result<TokenStatus, ObscuraError> {
        self.refresh_if_needed(false).await
    }

    pub async fn require_fresh_token(self: &Arc<Self>) -> Result<Credentials, ObscuraError> {
        if self.ensure_fresh_token().await? == TokenStatus::Rejected {
            return Err(ObscuraError::NotAuthenticated);
        }
        self.require_credentials()
    }

    pub async fn refresh(self: &Arc<Self>) -> Result<TokenStatus, ObscuraError> {
        self.refresh_if_needed(true).await
    }

    async fn refresh_if_needed(self: &Arc<Self>, force: bool) -> Result<TokenStatus, ObscuraError> {
        let mut rx = {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let version = st.generation;
            let Some(session) = st.phase.session_mut() else {
                return Ok(TokenStatus::Rejected);
            };
            if let Some(ref inflight) = session.refresh_in_flight
                && !inflight.handle.is_finished()
                && inflight.rx.borrow().is_none()
            {
                inflight.rx.clone()
            } else {
                if !force
                    && self.seconds_until_expiry(session.credentials.expires_at)
                        > FRESHNESS_MARGIN_S
                {
                    return Ok(TokenStatus::Fresh);
                }
                let current = session.credentials.clone();
                let (tx, rx) = watch::channel(None);
                let auth = Arc::clone(self);
                let handle = crate::runtime::spawn(async move {
                    let res = auth.perform_refresh(current, version).await;
                    let _ = tx.send(Some(res));
                });
                session.refresh_in_flight = Some(InFlightRefresh {
                    rx: rx.clone(),
                    handle,
                });
                rx
            }
        };

        loop {
            if let Some(res) = rx.borrow().clone() {
                return res;
            }
            if rx.changed().await.is_err() {
                return Ok(if self.credentials().is_none() {
                    TokenStatus::Rejected
                } else {
                    TokenStatus::Unavailable
                });
            }
        }
    }

    async fn perform_refresh(
        self: &Arc<Self>,
        current: Credentials,
        version: u64,
    ) -> Result<TokenStatus, ObscuraError> {
        let response = match self.api().refresh_session(&current.refresh_token).await {
            Ok(r) => r,
            Err(e) => {
                let failure_count = {
                    let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                    if st.generation != version {
                        return Ok(if st.phase.credentials().is_none() {
                            TokenStatus::Rejected
                        } else {
                            TokenStatus::Fresh
                        });
                    }
                    let Some(session) = st.phase.session_mut() else {
                        return Ok(TokenStatus::Rejected);
                    };
                    if session.credentials != current {
                        return Ok(TokenStatus::Fresh);
                    }
                    session.refresh_failures += 1;
                    session.refresh_failures as i32
                };
                if !matches!(
                    e,
                    ObscuraError::ConnectionFailed { .. } | ObscuraError::Http { .. }
                ) {
                    return Err(e);
                }
                self.logger
                    .token_refresh_failed(failure_count, e.to_string());
                if matches!(
                    e,
                    ObscuraError::Http {
                        status: 401 | 403,
                        ..
                    }
                ) {
                    if !matches!(self.end_session(Some((&current, version))), Ok(None))
                        && let Some(on_rejected) = self.on_rejected.get()
                    {
                        on_rejected();
                    }
                    return Ok(if self.credentials().is_none() {
                        TokenStatus::Rejected
                    } else {
                        TokenStatus::Fresh
                    });
                }
                return Ok(TokenStatus::Unavailable);
            }
        };

        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if st.generation != version || st.phase.credentials() != Some(&current) {
            return Ok(if st.phase.credentials().is_none() {
                TokenStatus::Rejected
            } else {
                TokenStatus::Fresh
            });
        }
        if response.user_id != current.user_id || response.device_id != current.device_id {
            return Err(ObscuraError::protocol(
                "Refresh returned credentials for another session",
            ));
        }
        let refreshed = Credentials {
            token: response.token,
            refresh_token: response.refresh_token,
            expires_at: response.expires_at,
            user_id: current.user_id,
            device_id: current.device_id,
            username: current.username,
        };
        self.stored("save", || self.storage.save(refreshed.clone()))?;
        if let Some(session) = st.phase.session_mut() {
            session.credentials = refreshed;
            session.refresh_failures = 0;
        }
        Ok(TokenStatus::Fresh)
    }

    fn start(
        self: &Arc<Self>,
        new_creds: Credentials,
        phase: fn(ActiveSession) -> SessionPhase,
    ) -> Result<(), ObscuraError> {
        let notify = {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            self.stored("save", || self.storage.save(new_creds.clone()))?;
            let was_authenticated = st.phase.auth_state() == AuthState::Authenticated;
            st.generation += 1;
            let auth = Arc::clone(self);
            let refresh_loop = crate::runtime::spawn(async move {
                auth.refresh_ahead_of_expiry().await;
            });
            st.phase = phase(ActiveSession {
                credentials: new_creds,
                refresh_loop,
                refresh_failures: 0,
                refresh_in_flight: None,
            });
            !was_authenticated && st.phase.auth_state() == AuthState::Authenticated
        };
        if notify {
            (self.on_auth_state_changed)(AuthState::Authenticated);
        }
        Ok(())
    }

    async fn refresh_ahead_of_expiry(self: Arc<Self>) {
        loop {
            let delay_ms = {
                let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                let Some(session) = st.phase.session() else {
                    return;
                };
                if session.refresh_failures == 0 {
                    let remaining_s = self.seconds_until_expiry(session.credentials.expires_at);
                    ((remaining_s.saturating_mul(800)).max(MIN_REFRESH_DELAY_MS as i64)) as u64
                } else {
                    retry_delay_ms(session.refresh_failures)
                }
            };
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            match self.refresh().await {
                Ok(TokenStatus::Rejected) => return,
                Ok(_) => {}
                Err(e) => {
                    self.logger
                        .log(format!("SESSION automatic refresh stopped: {e}"));
                    return;
                }
            }
        }
    }

    fn seconds_until_expiry(&self, expires_at: i64) -> i64 {
        expires_at - (self.clock)() / 1000
    }

    pub async fn require_unprovisioned(&self) -> Result<(), ObscuraError> {
        let (has_device, has_identity) = self
            .db
            .read(|conn| {
                Ok((
                    device_store::get_local(conn)?.is_some(),
                    SignalStore::has_identity(conn)?,
                ))
            })
            .await?;
        if has_device || has_identity {
            return Err(ObscuraError::invalid_arg(
                "Wipe the local device before provisioning another",
            ));
        }
        Ok(())
    }

    pub fn stop_background_tasks(&self) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(session) = st.phase.session_mut() {
            session.abort_tasks();
        }
    }

    fn stored<T>(
        &self,
        operation: &str,
        f: impl FnOnce() -> Result<T, ObscuraError>,
    ) -> Result<T, ObscuraError> {
        f().map_err(|e| ObscuraError::storage(format!("Session storage {operation} failed: {e}")))
    }
}

#[uniffi::export]
pub fn validate_username(username: &str) -> Result<(), ObscuraError> {
    let valid = (3..=50).contains(&username.len())
        && username
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid {
        return Err(ObscuraError::invalid_arg("Invalid username"));
    }
    Ok(())
}

fn validate_login(username: &str, password: &str) -> Result<(), ObscuraError> {
    if username.trim().is_empty() || password.trim().is_empty() {
        return Err(ObscuraError::invalid_arg(
            "Username and password must not be blank",
        ));
    }
    validate_username(username)
}

pub fn retry_delay_ms(failures: u32) -> u64 {
    let shift = failures.saturating_sub(1).min(6);
    (5_000u64 << shift).min(300_000)
}

#[cfg(test)]
pub(crate) fn signed_in_for_test(http: crate::network::http::HttpClient) -> Arc<AuthManager> {
    struct NoStorage;
    impl SessionStorage for NoStorage {
        fn load(&self) -> Result<Option<PersistedSession>, ObscuraError> {
            Ok(None)
        }
        fn save(&self, _: PersistedSession) -> Result<(), ObscuraError> {
            Ok(())
        }
        fn clear(&self) -> Result<(), ObscuraError> {
            Ok(())
        }
    }
    struct NoLogger;
    impl ObscuraLogger for NoLogger {
        fn log(&self, _: String) {}
        fn decrypt_failed(&self, _: String) {}
        fn ack_failed(&self, _: String) {}
        fn token_refresh_failed(&self, _: i32, _: String) {}
        fn pre_key_sync_failed(&self, _: String) {}
        fn identity_changed(&self) {}
        fn session_establish_failed(&self, _: String) {}
        fn database_error(&self, _: String, _: String, _: String) {}
    }
    let auth = AuthManager::new(
        DbHandle::open(None, &[], None).unwrap(),
        Arc::new(NoStorage),
        "test".to_owned(),
        Arc::new(NoLogger),
        Arc::new(|_| {}),
        Arc::new(crate::runtime::now_ms),
        AuthApi::new(http),
    );
    let credentials = Credentials {
        token: "tok_test".to_owned(),
        refresh_token: "refresh_test".to_owned(),
        expires_at: crate::runtime::now_ms() / 1000 + 3600,
        user_id: uuid::Uuid::new_v4().to_string(),
        device_id: uuid::Uuid::new_v4().to_string(),
        username: "test".to_owned(),
    };
    auth.start(credentials, SessionPhase::Authenticated)
        .unwrap();
    auth
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_username_checks_length_and_characters() {
        assert!(validate_username("alice_123").is_ok());
        assert!(validate_username("ab").is_err());
        assert!(validate_username("bad-name!").is_err());
    }
}
