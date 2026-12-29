use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use libsignal_protocol::{IdentityKeyPair, KeyPair, PrivateKey};
use prost::Message as _;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::crypto::{attachment, link, prekeys};
use crate::error::ObscuraError;
use crate::proto::client::{EntrySnapshot, HistorySnapshot, LinkBundle, LinkCode};
use crate::store::device_store;
use crate::store::friend_store::{self, FriendList};
use crate::store::history_sync;
use crate::store::signal_store::SignalStore;
use crate::types::{DeviceInfo, Friend};
use crate::wire::uuid_codec::is_uuid;

use super::ObscuraClient;

const LINK_POLL_MS: u64 = 250;

/// Identifies one `begin_link` request. Its token is minted when the request is,
/// so a `cancel_link` that lands before `complete_link` starts still cancels it.
#[derive(Clone)]
pub(super) struct LinkTicket {
    id: u64,
    token: CancellationToken,
}

/// A link this device asked for, until its primary approves it.
#[derive(uniffi::Object, Clone)]
pub struct LinkRequest {
    code: String,
    session_id: String,
    user_id: String,
    expires_at: i64,
    ephemeral_private_key: PrivateKey,
    username: String,
    device_name: String,
    ticket: LinkTicket,
}

impl std::fmt::Debug for LinkRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkRequest")
            .field("session_id", &self.session_id)
            .field("user_id", &self.user_id)
            .field("expires_at", &self.expires_at)
            .field("username", &self.username)
            .field("device_name", &self.device_name)
            .finish_non_exhaustive()
    }
}

#[uniffi::export]
impl LinkRequest {
    pub fn code(&self) -> String {
        self.code.clone()
    }
}

#[derive(Default)]
enum LinkPhase {
    #[default]
    Idle,
    /// The newest request, not being completed right now.
    Requested(LinkTicket),
    /// The newest request, inside `complete_link`.
    InFlight(LinkTicket),
}

#[derive(Default)]
pub(super) struct LinkCoordinator {
    phase: Mutex<LinkPhase>,
    next_id: AtomicU64,
    done_notify: Notify,
}

impl LinkCoordinator {
    fn lock(&self) -> std::sync::MutexGuard<'_, LinkPhase> {
        self.phase.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Registers a new request, superseding (cancelling) any earlier one.
    pub(super) fn request(&self) -> LinkTicket {
        let ticket = LinkTicket {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            token: CancellationToken::new(),
        };
        match std::mem::replace(&mut *self.lock(), LinkPhase::Requested(ticket.clone())) {
            LinkPhase::Requested(prev) | LinkPhase::InFlight(prev) => prev.token.cancel(),
            LinkPhase::Idle => {}
        }
        ticket
    }

    /// Marks `ticket` in flight, unless it was cancelled, superseded, or is
    /// already being completed.
    pub(super) fn start(&self, ticket: &LinkTicket) -> Result<(), ObscuraError> {
        let mut phase = self.lock();
        match &*phase {
            LinkPhase::Requested(t) if t.id == ticket.id && !t.token.is_cancelled() => {
                *phase = LinkPhase::InFlight(ticket.clone());
                Ok(())
            }
            LinkPhase::InFlight(t) if t.id == ticket.id => {
                Err(ObscuraError::link_failed("Link already in progress"))
            }
            _ => Err(ObscuraError::link_failed("Link cancelled")),
        }
    }

    /// Ends `ticket`'s completion attempt. An uncancelled request stays
    /// requested so `complete_link` can be retried after a transient error.
    pub(super) fn finish(&self, ticket: &LinkTicket) {
        {
            let mut phase = self.lock();
            if matches!(&*phase, LinkPhase::InFlight(t) if t.id == ticket.id) {
                *phase = if ticket.token.is_cancelled() {
                    LinkPhase::Idle
                } else {
                    LinkPhase::Requested(ticket.clone())
                };
            }
        }
        self.done_notify.notify_waiters();
    }

    pub(super) fn cancel_now(&self) {
        let mut phase = self.lock();
        match &*phase {
            LinkPhase::Requested(t) => {
                t.token.cancel();
                *phase = LinkPhase::Idle;
            }
            LinkPhase::InFlight(t) => t.token.cancel(),
            LinkPhase::Idle => {}
        }
    }

    pub(super) async fn cancel_and_wait(&self) {
        self.cancel_now();
        loop {
            let notified = self.done_notify.notified();
            if !matches!(&*self.lock(), LinkPhase::InFlight(_)) {
                break;
            }
            notified.await;
        }
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl ObscuraClient {
    pub async fn begin_link(
        &self,
        username: String,
        password: String,
        device_name: String,
    ) -> Result<Arc<LinkRequest>, ObscuraError> {
        if device_name.trim().is_empty() {
            return Err(ObscuraError::invalid_arg("deviceName must not be blank"));
        }
        let session = self
            .auth
            .take_or_create_link_session(&username, &password)
            .await?;
        let ephemeral = KeyPair::generate(&mut rand::rng());
        let code_proto = LinkCode {
            session_id: session.id.clone(),
            ephemeral_public_key: ephemeral.public_key.serialize().into_vec(),
            device_name: device_name.clone(),
        };
        Ok(Arc::new(LinkRequest {
            code: link::encode_code(&code_proto),
            session_id: session.id,
            user_id: session.user_id,
            expires_at: session.expires_at,
            ephemeral_private_key: ephemeral.private_key,
            username,
            device_name,
            ticket: self.link_coordinator.request(),
        }))
    }

    pub async fn complete_link(&self, request: Arc<LinkRequest>) -> Result<(), ObscuraError> {
        let ticket = &request.ticket;
        self.link_coordinator.start(ticket)?;
        let res = self.complete_link_inner(&request, &ticket.token).await;
        self.link_coordinator.finish(ticket);
        res
    }

    pub async fn cancel_link(&self) {
        self.link_coordinator.cancel_and_wait().await;
    }

    pub async fn approve_link(&self, code: String) -> Result<(), ObscuraError> {
        let self_creds = self.require_primary().await?;
        let link_code = link::decode_code(&code)?;

        let (identity_bytes, friend_list) = self
            .db
            .read(|conn| {
                let (identity, _) = SignalStore::get_local_identity(conn)?
                    .ok_or_else(|| ObscuraError::storage("Identity not initialized"))?;
                let list = friend_store::list(conn)?;
                Ok((identity.serialize().into_vec(), list))
            })
            .await?;

        let history = self.upload_history_snapshot().await?;
        let bundle = LinkBundle {
            identity_key_pair: identity_bytes,
            user_id: self_creds.user_id,
            primary_device_id: self_creds.device_id,
            username: self_creds.username,
            friend_list_version: friend_list.version,
            friends: friend_list.friends.iter().map(Friend::to_proto).collect(),
            history,
        };
        let envelope = link::seal(&bundle.encode_to_vec(), &link_code.peer_public_key)?;
        match self
            .api
            .approve_link_session(&link_code.session_id, envelope.encode_to_vec())
            .await
        {
            Ok(()) => Ok(()),
            Err(ObscuraError::Http { status: 404, .. }) => {
                Err(ObscuraError::link_failed("Link session expired or unknown"))
            }
            Err(e) => Err(e),
        }
    }

    pub async fn devices(&self) -> Result<Vec<DeviceInfo>, ObscuraError> {
        let self_creds = self.auth.require_fresh_token().await?;
        let list = self.api.fetch_own_devices().await?;
        if list.iter().filter(|d| d.is_primary).count() != 1 {
            return Err(ObscuraError::protocol("The account has no primary device"));
        }
        Ok(list
            .into_iter()
            .map(|d| DeviceInfo {
                is_this_device: d.device_id == self_creds.device_id,
                device_id: d.device_id,
                name: d.name,
                is_primary: d.is_primary,
            })
            .collect())
    }

    pub async fn unlink_device(&self, device_id: String) -> Result<(), ObscuraError> {
        let self_creds = self.auth.require_fresh_token().await?;
        let primary = self.is_primary().await?;
        if device_id == self_creds.device_id && primary {
            return Err(ObscuraError::invalid_arg(
                "The primary device cannot unlink itself; reset the account instead",
            ));
        }
        if device_id == self_creds.device_id {
            self.api.delete_device(&device_id).await?;
            self.wipe_device_internal(false).await
        } else if !primary {
            Err(ObscuraError::NotPrimary)
        } else {
            self.api.delete_device(&device_id).await?;
            let uid = self_creds.user_id;
            let dev = device_id;
            self.db
                .write_tx(move |ctx| device_store::remove(ctx.conn, &uid, &[dev]))
                .await
        }
    }
}

impl ObscuraClient {
    async fn complete_link_inner(
        &self,
        request: &LinkRequest,
        token: &CancellationToken,
    ) -> Result<(), ObscuraError> {
        self.auth.require_unprovisioned().await?;
        let envelope_bytes = self.await_approval(request, token).await?;
        let bundle_bytes = link::open(&envelope_bytes, &request.ephemeral_private_key)?;
        let bundle = LinkBundle::decode(&bundle_bytes[..])
            .map_err(|_| ObscuraError::protocol("Invalid link bundle"))?;

        if bundle.user_id != request.user_id {
            return Err(ObscuraError::protocol("Link bundle is for another account"));
        }
        if !is_uuid(&bundle.primary_device_id) {
            return Err(ObscuraError::protocol(
                "Invalid primary device in link bundle",
            ));
        }
        let identity = IdentityKeyPair::try_from(&bundle.identity_key_pair[..])
            .map_err(|_| ObscuraError::protocol("Invalid identity in link bundle"))?;

        let friends = bundle
            .friends
            .iter()
            .map(|rec| {
                Friend::from_proto(rec)
                    .ok_or_else(|| ObscuraError::protocol("Invalid friend in link bundle"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let friend_list = FriendList {
            version: bundle.friend_list_version,
            friends,
        };

        let now = (self.clock)();
        let keys = prekeys::generate_provisioning_keys(identity, now).await?;
        self.auth
            .provision_linked(
                &request.user_id,
                &bundle.primary_device_id,
                &request.username,
                &request.device_name,
                keys,
                &request.session_id,
                move |ctx| friend_store::replace(ctx, &friend_list, now),
            )
            .await?;

        let restored = match bundle.history {
            Some(ref history) => self.restore_history_snapshot(history).await,
            None => Ok(()),
        };
        // The device is installed whatever became of its history, so it must come online.
        let connected = self.connect().await;
        self.auth.publish_authenticated();
        restored.and(connected)
    }

    async fn await_approval(
        &self,
        request: &LinkRequest,
        token: &CancellationToken,
    ) -> Result<Vec<u8>, ObscuraError> {
        while (self.clock)() / 1000 < request.expires_at {
            if token.is_cancelled() {
                return Err(ObscuraError::link_failed("Link cancelled"));
            }
            let fetch_fut = self.auth.api().await_link_session(&request.session_id);
            let res = tokio::select! {
                _ = token.cancelled() => return Err(ObscuraError::link_failed("Link cancelled")),
                r = fetch_fut => r,
            };
            match res {
                Ok(Some(body)) => return Ok(body),
                Ok(None) => {}
                Err(ObscuraError::Http { status: 404, .. }) => {
                    return Err(ObscuraError::link_failed("Link session expired or unknown"));
                }
                Err(e) => return Err(e),
            }
            tokio::select! {
                _ = token.cancelled() => return Err(ObscuraError::link_failed("Link cancelled")),
                _ = tokio::time::sleep(Duration::from_millis(LINK_POLL_MS)) => {}
            }
        }
        Err(ObscuraError::link_failed("Link session expired"))
    }

    async fn upload_history_snapshot(&self) -> Result<Option<HistorySnapshot>, ObscuraError> {
        let Some(snapshot) = self
            .db
            .read({
                let now = (self.clock)();
                move |conn| history_sync::export_snapshot(conn, now)
            })
            .await?
        else {
            return Ok(None);
        };
        let encrypted = attachment::encrypt(&snapshot.encode_to_vec())?;
        self.auth.require_fresh_token().await?;
        Ok(Some(HistorySnapshot {
            attachment_id: self.api.upload_attachment(encrypted.ciphertext).await?,
            content_key: encrypted.content_key.to_vec(),
            nonce: encrypted.nonce.to_vec(),
        }))
    }

    async fn restore_history_snapshot(
        &self,
        history: &HistorySnapshot,
    ) -> Result<(), ObscuraError> {
        let ciphertext = self.fetch_ciphertext(&history.attachment_id).await?;
        let plaintext = attachment::decrypt(&ciphertext, &history.content_key, &history.nonce)?;
        let snapshot = EntrySnapshot::decode(&plaintext[..])
            .map_err(|_| ObscuraError::protocol("Invalid history snapshot"))?;
        let now = (self.clock)();
        self.db
            .write_tx(move |ctx| history_sync::import_snapshot(ctx.conn, snapshot, now))
            .await
    }
}
