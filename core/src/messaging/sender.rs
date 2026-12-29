use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use tokio::sync::Mutex as AsyncMutex;

use crate::auth::AuthManager;
use crate::error::ObscuraError;
use crate::messaging::messenger::{
    Messenger, PeerBundle, UserSubmission, parse_peer_bundles, require_consistent,
};
use crate::network::api::APIClient;
use crate::network::transport::ObscuraLogger;
use crate::proto::client::{ClientMessage, client_message::Payload};
use crate::store::{DbHandle, device_store};
use crate::wire::uuid_codec::is_uuid;

pub const MAX_ROUNDS: usize = 3;
/// The server's limit on both recipients and submissions in one request.
pub const MAX_BATCH: usize = 100;

/// Single source of truth for whether a `ClientMessage` should skip server-side
/// push wakeups (`SendMessageRequest.silent = true`). Only direct messages, pix,
/// and friend requests trigger alerting pushes; everything else delivers over
/// WebSocket and queues silently.
pub fn is_silent(msg: &ClientMessage) -> bool {
    !matches!(
        msg.payload,
        Some(Payload::DirectMessage(_) | Payload::Pix(_) | Payload::FriendRequest(_))
    )
}

/// Each recipient's outcome: `Ok` once all their devices have the message.
pub type SendResults = Vec<(String, Result<(), ObscuraError>)>;

/// Recipients prepared for one request.
#[derive(Default)]
struct Batch {
    user_ids: Vec<String>,
    submissions: Vec<UserSubmission>,
}

impl Batch {
    fn fits(&self, submissions: usize) -> bool {
        self.user_ids.is_empty()
            || (self.user_ids.len() < MAX_BATCH
                && self.submissions.len() + submissions <= MAX_BATCH)
    }
}

#[derive(Clone)]
pub struct MessageSender {
    api: APIClient,
    messenger: Messenger,
    db: DbHandle,
    logger: Arc<dyn ObscuraLogger>,
    auth: Arc<AuthManager>,
    recipient_locks: Arc<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>>,
}

impl MessageSender {
    pub fn new(
        api: APIClient,
        messenger: Messenger,
        db: DbHandle,
        logger: Arc<dyn ObscuraLogger>,
        auth: Arc<AuthManager>,
    ) -> Self {
        Self {
            api,
            messenger,
            db,
            logger,
            auth,
            recipient_locks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Sends `message` to every device of each user, except this one.
    pub async fn send(
        &self,
        user_ids: &[String],
        message: &ClientMessage,
        silent: bool,
    ) -> SendResults {
        let mut seen = HashSet::new();
        let users: Vec<String> = user_ids
            .iter()
            .filter(|u| seen.insert(u.as_str()))
            .cloned()
            .collect();

        // Acquire per-user locks in sorted order to prevent deadlocks across overlapping batches.
        let mut sorted_users = users.clone();
        sorted_users.sort();
        let lock_arcs: Vec<Arc<AsyncMutex<()>>> = {
            let mut map = self
                .recipient_locks
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            sorted_users
                .iter()
                .map(|u| {
                    Arc::clone(
                        map.entry(u.clone())
                            .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
                    )
                })
                .collect()
        };
        let mut guards = Vec::with_capacity(lock_arcs.len());
        for arc in &lock_arcs {
            guards.push(arc.lock().await);
        }

        let mut results = SendResults::new();
        let mut pending = users;
        for _ in 0..MAX_ROUNDS {
            let mut unsettled = Vec::new();
            let mut batch = Batch::default();
            for user_id in std::mem::take(&mut pending) {
                match self.prepare(&user_id, message).await {
                    Ok(Some(submissions)) => {
                        if !batch.fits(submissions.len()) {
                            self.submit(
                                std::mem::take(&mut batch),
                                silent,
                                &mut results,
                                &mut unsettled,
                            )
                            .await;
                        }
                        batch.user_ids.push(user_id);
                        batch.submissions.extend(submissions);
                    }
                    Ok(None) => unsettled.push(user_id),
                    Err(e) => {
                        self.logger.session_establish_failed(e.to_string());
                        results.push((user_id, Err(e)));
                    }
                }
            }
            if !batch.user_ids.is_empty() {
                self.submit(batch, silent, &mut results, &mut unsettled)
                    .await;
            }
            pending = unsettled;
            if pending.is_empty() {
                break;
            }
        }
        results.extend(pending.into_iter().map(|user_id| {
            let reason = format!("Devices still not covered after {MAX_ROUNDS} rounds");
            (user_id, Err(ObscuraError::send_failed(reason)))
        }));
        results
    }

    /// Encrypts for each of the user's devices; `None` if a session is still missing.
    async fn prepare(
        &self,
        user_id: &str,
        message: &ClientMessage,
    ) -> Result<Option<Vec<UserSubmission>>, ObscuraError> {
        if !is_uuid(user_id) {
            return Err(ObscuraError::invalid_arg("Invalid user ID"));
        }
        let Some((targets, is_self)) = self.session_targets(user_id).await? else {
            return Ok(None);
        };
        if targets.is_empty() && !is_self {
            return Err(no_devices());
        }
        let mut submissions = Vec::with_capacity(targets.len());
        for device_id in targets {
            let submission = self
                .messenger
                .prepare_submission(&device_id, message)
                .await?;
            submissions.push(UserSubmission {
                user_id: user_id.to_owned(),
                device_id,
                submission,
            });
        }
        Ok(Some(submissions))
    }

    /// Sends one request, recording settled recipients and returning the rest to `unsettled`.
    async fn submit(
        &self,
        batch: Batch,
        silent: bool,
        results: &mut SendResults,
        unsettled: &mut Vec<String>,
    ) {
        let outcome = match self
            .messenger
            .submit(&batch.user_ids, &batch.submissions, silent)
            .await
        {
            Ok(outcome) => outcome,
            Err(e) => {
                let failed = batch.user_ids.into_iter().map(|u| (u, Err(e.clone())));
                results.extend(failed);
                return;
            }
        };

        for user_id in batch.user_ids {
            let (invalid, valid): (Vec<String>, Vec<String>) = batch
                .submissions
                .iter()
                .filter(|s| s.user_id == user_id)
                .map(|s| s.device_id.clone())
                .partition(|d| outcome.invalid_device_ids.contains(d));
            let missing = outcome.mismatches.get(&user_id).cloned();
            let lost_all_devices = valid.is_empty() && !invalid.is_empty();
            let mismatched = missing.is_some();
            if mismatched || !invalid.is_empty() {
                let uid = user_id.clone();
                let updated = self
                    .db
                    .write_tx(move |ctx| {
                        device_store::remove(ctx.conn, &uid, &invalid)?;
                        device_store::add_many(ctx.conn, &uid, &missing.unwrap_or_default())
                    })
                    .await;
                if let Err(e) = updated {
                    results.push((user_id, Err(e)));
                    continue;
                }
            }
            if mismatched {
                unsettled.push(user_id);
            } else if lost_all_devices && !self.is_self(&user_id) {
                results.push((user_id, Err(no_devices())));
            } else {
                results.push((user_id, Ok(())));
            }
        }
    }

    fn is_self(&self, user_id: &str) -> bool {
        self.auth
            .credentials()
            .is_some_and(|c| c.user_id == user_id)
    }

    async fn targets_of(&self, user_id: &str) -> Result<(Vec<String>, bool), ObscuraError> {
        let uid = user_id.to_owned();
        let all = self
            .db
            .read(move |conn| device_store::devices_of(conn, &uid))
            .await?;
        let self_dev = self.auth.device_id();
        let is_self = self_dev.as_ref().is_some_and(|s| all.contains(s));
        let targets = all
            .into_iter()
            .filter(|d| self_dev.as_deref() != Some(d.as_str()))
            .collect();
        Ok((targets, is_self))
    }

    async fn session_targets(
        &self,
        user_id: &str,
    ) -> Result<Option<(Vec<String>, bool)>, ObscuraError> {
        let (existing_targets, is_self) = self.targets_of(user_id).await?;
        if existing_targets.is_empty() && !is_self {
            let bundles = self.fetch_all(user_id).await?;
            self.establish(user_id, bundles).await?;
        }

        let (current_targets, _) = self.targets_of(user_id).await?;
        let mut missing_bundles = Vec::new();
        for dev in current_targets {
            if !self.messenger.has_session(&dev).await?
                && let Some(bundle) = self.fetch_one(user_id, &dev).await?
            {
                missing_bundles.push(bundle);
            }
        }
        self.establish(user_id, missing_bundles).await?;

        let (final_targets, is_self) = self.targets_of(user_id).await?;
        for dev in &final_targets {
            if !self.messenger.has_session(dev).await? {
                return Ok(None);
            }
        }
        Ok(Some((final_targets, is_self)))
    }

    async fn fetch_all(&self, user_id: &str) -> Result<Vec<PeerBundle>, ObscuraError> {
        let self_dev = self.auth.device_id();
        match self.api.fetch_pre_key_bundles(user_id).await {
            Ok(values) => {
                let bundles = parse_peer_bundles(values)?;
                Ok(bundles
                    .into_iter()
                    .filter(|b| self_dev.as_deref() != Some(b.device_id.as_str()))
                    .collect())
            }
            Err(ObscuraError::Http { status: 404, .. }) => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    async fn fetch_one(
        &self,
        user_id: &str,
        device_id: &str,
    ) -> Result<Option<PeerBundle>, ObscuraError> {
        match self.api.fetch_pre_key_bundle(user_id, device_id).await {
            Ok(val) => {
                let bundle = PeerBundle::try_from(val)?;
                if bundle.device_id != device_id {
                    return Err(ObscuraError::protocol(
                        "Bundle names a different device than was requested",
                    ));
                }
                Ok(Some(bundle))
            }
            Err(ObscuraError::Http { status: 404, .. }) => {
                let uid = user_id.to_owned();
                let dev = device_id.to_owned();
                self.db
                    .write_tx(move |ctx| device_store::remove(ctx.conn, &uid, &[dev]))
                    .await?;
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    async fn establish(&self, user_id: &str, bundles: Vec<PeerBundle>) -> Result<(), ObscuraError> {
        if bundles.is_empty() {
            return Ok(());
        }
        require_consistent(&bundles)?;
        for peer in bundles {
            self.messenger
                .establish_session_with_device(user_id, peer)
                .await?;
        }
        Ok(())
    }
}

fn no_devices() -> ObscuraError {
    ObscuraError::protocol("No devices found")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::client::{
        DirectMessage, FriendAccept, FriendListSync, FriendRequest, PixMessage, ProfileUpdate,
        SeenReceipt, StoryPost, TypingSignal,
    };

    fn msg(payload: Option<Payload>) -> ClientMessage {
        ClientMessage {
            timestamp: 1,
            payload,
        }
    }

    #[test]
    fn is_silent_alerts_only_for_dm_pix_and_friend_request() {
        assert!(!is_silent(&msg(Some(Payload::DirectMessage(
            DirectMessage::default()
        )))));
        assert!(!is_silent(&msg(Some(Payload::Pix(PixMessage::default())))));
        assert!(!is_silent(&msg(Some(Payload::FriendRequest(
            FriendRequest::default()
        )))));

        assert!(is_silent(&msg(Some(Payload::TypingSignal(
            TypingSignal::default()
        )))));
        assert!(is_silent(&msg(Some(Payload::SeenReceipt(
            SeenReceipt::default()
        )))));
        assert!(is_silent(&msg(Some(Payload::Story(StoryPost::default())))));
        assert!(is_silent(&msg(Some(Payload::Profile(
            ProfileUpdate::default()
        )))));
        assert!(is_silent(&msg(Some(Payload::FriendAccept(
            FriendAccept::default()
        )))));
        assert!(is_silent(&msg(Some(Payload::FriendListSync(
            FriendListSync::default()
        )))));
        assert!(is_silent(&msg(None)));
    }
}
