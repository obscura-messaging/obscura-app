use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use prost::Message as _;

use crate::auth::AuthManager;
use crate::error::ObscuraError;
use crate::messaging::messenger::{Messenger, PeerBundle, parse_peer_bundles, require_consistent};
use crate::network::session_api::SessionApi;
use crate::network::transport::ObscuraLogger;
use crate::proto::client::ClientMessage;
use crate::proto::server::{SendMessageRequest, SendMessageResponse, send_message_request};
use crate::store::{DbHandle, device_store};
use crate::wire::uuid_codec::{is_uuid, uuid_string, uuid_to_bytes};

pub const MAX_ROUNDS: usize = 3;
/// The server's limit on both recipients and submissions in one request.
pub const MAX_BATCH: usize = 100;

#[derive(Debug, Clone)]
pub struct UserSubmission {
    pub user_id: String,
    pub device_id: String,
    pub submission: send_message_request::Submission,
}

/// What the server did with a request. Recipients in `mismatches` got nothing and must be sent
/// again with their missing devices covered; the rest are settled.
#[derive(Debug, Clone, Default)]
pub struct SubmitOutcome {
    pub invalid_device_ids: HashSet<String>,
    pub mismatches: HashMap<String, Vec<String>>,
}

pub fn decode_submission_results(
    user_ids: &[String],
    submissions: &[UserSubmission],
    response: &SendMessageResponse,
) -> Result<SubmitOutcome, ObscuraError> {
    let targeted_devices: HashSet<&str> =
        submissions.iter().map(|s| s.device_id.as_str()).collect();

    let mut invalid_device_ids = HashSet::new();
    for bytes in &response.invalid_device_ids {
        let Some(id) = uuid_string(bytes) else {
            return Err(ObscuraError::protocol(
                "Response contains unknown or duplicate invalid device IDs",
            ));
        };
        if !targeted_devices.contains(id.as_str()) || !invalid_device_ids.insert(id) {
            return Err(ObscuraError::protocol(
                "Response contains unknown or duplicate invalid device IDs",
            ));
        }
    }

    let addressed: HashSet<&str> = user_ids.iter().map(String::as_str).collect();
    let mut mismatches: HashMap<String, Vec<String>> = HashMap::new();
    for m in &response.device_mismatches {
        let Some(user) = uuid_string(&m.user_id) else {
            return Err(ObscuraError::protocol(
                "Response contains an inconsistent device mismatch",
            ));
        };
        if !addressed.contains(user.as_str()) || mismatches.contains_key(&user) {
            return Err(ObscuraError::protocol(
                "Response contains an inconsistent device mismatch",
            ));
        }
        let missing = m
            .missing_device_ids
            .iter()
            .map(|dev_bytes| {
                uuid_string(dev_bytes)
                    .ok_or_else(|| ObscuraError::protocol("Response contains an invalid device ID"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        mismatches.insert(user, missing);
    }

    Ok(SubmitOutcome {
        invalid_device_ids,
        mismatches,
    })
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
    api: SessionApi,
    messenger: Messenger,
    db: DbHandle,
    logger: Arc<dyn ObscuraLogger>,
    auth: Arc<AuthManager>,
}

impl MessageSender {
    pub fn new(
        api: SessionApi,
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
            let Some(submission) = self
                .messenger
                .prepare_submission(&device_id, message)
                .await?
            else {
                return Ok(None);
            };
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
            .request(&batch.user_ids, &batch.submissions, silent)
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

    async fn request(
        &self,
        user_ids: &[String],
        submissions: &[UserSubmission],
        silent: bool,
    ) -> Result<SubmitOutcome, ObscuraError> {
        let mut by_user: HashMap<&str, Vec<send_message_request::Submission>> = HashMap::new();
        for sub in submissions {
            by_user
                .entry(sub.user_id.as_str())
                .or_default()
                .push(sub.submission.clone());
        }
        let recipients = user_ids
            .iter()
            .map(|uid| {
                Ok(send_message_request::Recipient {
                    user_id: uuid_to_bytes(uid)?,
                    submissions: by_user.remove(uid.as_str()).unwrap_or_default(),
                })
            })
            .collect::<Result<Vec<_>, ObscuraError>>()?;
        let req = SendMessageRequest { recipients, silent };
        let resp_bytes = self.api.send_message(req.encode_to_vec()).await?;
        let resp = SendMessageResponse::decode(&resp_bytes[..])
            .map_err(|e| ObscuraError::protocol(format!("Invalid SendMessageResponse: {e}")))?;
        decode_submission_results(user_ids, submissions, &resp)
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
