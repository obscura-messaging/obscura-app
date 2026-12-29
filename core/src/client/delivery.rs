use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::auth::Credentials;
use crate::error::ObscuraError;
use crate::store::content_store;
use crate::store::outbox::{self, Lane, Outcome, Outgoing, Owed, OwedToServer};
use crate::types::ConnectionState;
use crate::wire::codec;

use super::ObscuraClient;
use super::interruptible::Interruptible;

const RETRY_BASE_MS: u64 = 2_000;
/// Caps the backoff at `RETRY_BASE_MS << 7`, about four minutes.
const MAX_RETRY_SHIFT: u32 = 7;

#[derive(Default)]
struct Passes {
    requested: u64,
    finished: u64,
}

impl Passes {
    fn pending(&self) -> bool {
        self.requested > self.finished
    }
}

/// Wakes and awaits the one worker of a lane.
#[derive(Default)]
struct Worker {
    passes: watch::Sender<Passes>,
    /// The pass under way. Interrupted, what it has not sent stays owed.
    pass: Interruptible,
}

pub(super) struct Delivery {
    devices: Worker,
    server: Worker,
    retry_base_ms: AtomicU64,
}

impl Default for Delivery {
    fn default() -> Self {
        Self {
            devices: Worker::default(),
            server: Worker::default(),
            retry_base_ms: AtomicU64::new(RETRY_BASE_MS),
        }
    }
}

impl Delivery {
    fn worker(&self, lane: Lane) -> &Worker {
        match lane {
            Lane::Devices => &self.devices,
            Lane::Server => &self.server,
        }
    }

    pub(super) fn wake(&self, lane: Lane) {
        self.worker(lane).passes.send_modify(|p| p.requested += 1);
    }

    pub(super) async fn interrupt(&self) {
        self.server.pass.interrupt().await;
        self.devices.pass.interrupt().await;
    }

    fn retry_delay(&self, failures: u32) -> Duration {
        let shift = failures.saturating_sub(1).min(MAX_RETRY_SHIFT);
        Duration::from_millis(self.retry_base_ms.load(Ordering::Relaxed) << shift)
    }

    /// Runs a pass per wake, and repeats failed ones with backoff while connected; connecting
    /// wakes it otherwise.
    pub(super) fn spawn_worker(
        self: Arc<Self>,
        lane: Lane,
        client: Weak<ObscuraClient>,
    ) -> JoinHandle<()> {
        crate::runtime::spawn(async move {
            let worker = self.worker(lane);
            let mut passes = worker.passes.subscribe();
            let mut failures = 0;
            let mut stuck_at = None;
            loop {
                let retrying = failures > 0
                    && tokio::time::timeout(
                        self.retry_delay(failures),
                        passes.wait_for(Passes::pending),
                    )
                    .await
                    .is_err();
                if retrying {
                    let Some(client) = client.upgrade() else {
                        return;
                    };
                    if client.connection_state() != ConnectionState::Connected {
                        failures = 0;
                        continue;
                    }
                    self.wake(lane);
                } else {
                    failures = 0;
                    let _ = passes.wait_for(Passes::pending).await;
                }
                let requested = passes.borrow().requested;
                let Some(client) = client.upgrade() else {
                    return;
                };
                failures = match client.delivery_pass(lane, &mut stuck_at).await {
                    Next::Retry => failures + 1,
                    Next::AwaitWake => 0,
                };
                drop(client);
                worker.passes.send_modify(|p| p.finished = requested);
            }
        })
    }
}

#[derive(PartialEq)]
enum Job {
    Devices(Owed),
    Server(OwedToServer),
}

enum Next {
    Retry,
    AwaitWake,
}

/// How a failed send affects the rest of the pass.
#[derive(Clone, Copy, PartialEq)]
enum Failure {
    SignedOut,
    /// Nothing else would get through either.
    Unreachable,
    Transient,
    /// Repeating it is pointless until something changes, so it schedules no retry.
    Refused,
}

impl From<&ObscuraError> for Failure {
    fn from(e: &ObscuraError) -> Self {
        match e {
            ObscuraError::NotAuthenticated => Self::SignedOut,
            ObscuraError::ConnectionFailed { .. }
            | ObscuraError::Http {
                status: 429 | 502..=504,
                ..
            } => Self::Unreachable,
            ObscuraError::Http {
                status: 400..=407 | 409..=499,
                ..
            }
            | ObscuraError::InvalidArgument { .. }
            | ObscuraError::ProtocolViolation { .. } => Self::Refused,
            _ => Self::Transient,
        }
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl ObscuraClient {
    pub async fn register_push_token(&self, token: String) -> Result<(), ObscuraError> {
        self.auth.require_credentials()?;
        self.db
            .write_tx(move |ctx| outbox::owe_push_token(ctx, &token))
            .await
    }
}

impl ObscuraClient {
    /// Waits up to `limit` for the deliveries already under way or due now. Rows waiting for a
    /// retry or a connection do not hold it up.
    pub async fn wait_for_delivery(&self, limit: Duration) {
        let _ = tokio::time::timeout(limit, async {
            // In this order, as an upload that gets through wakes the other lane.
            for lane in [Lane::Server, Lane::Devices] {
                let mut passes = self.delivery.worker(lane).passes.subscribe();
                let _ = passes.wait_for(|p| !p.pending()).await;
            }
        })
        .await;
    }

    pub fn set_delivery_retry_base(&self, base: Duration) {
        self.delivery
            .retry_base_ms
            .store(base.as_millis() as u64, Ordering::Relaxed);
    }

    async fn delivery_pass(&self, lane: Lane, stuck_at: &mut Option<Job>) -> Next {
        let pass = self
            .delivery
            .worker(lane)
            .pass
            .run(async {
                let session = self.auth.generation();
                let own = self.auth.require_credentials()?;
                self.deliver_owed(lane, &own, session, stuck_at).await
            })
            .await;
        match pass {
            None | Some(Err(ObscuraError::NotAuthenticated)) => Next::AwaitWake,
            Some(Ok(next)) => next,
            Some(Err(e)) => {
                self.log(format!("DELIVERY interrupted: {e}"));
                Next::Retry
            }
        }
    }

    /// Tries everything owed once. A pass cut short by an unreachable server leaves `stuck_at`
    /// where it stopped, so the next one starts with what is behind it.
    async fn deliver_owed(
        &self,
        lane: Lane,
        own: &Credentials,
        session: u64,
        stuck_at: &mut Option<Job>,
    ) -> Result<Next, ObscuraError> {
        let now = (self.clock)();
        let mut jobs: Vec<Job> = self
            .db
            .read(move |conn| {
                Ok(match lane {
                    Lane::Devices => outbox::all_owed(conn, now)?
                        .into_iter()
                        .map(Job::Devices)
                        .collect(),
                    Lane::Server => outbox::all_owed_to_server(conn, now)?
                        .into_iter()
                        .map(Job::Server)
                        .collect(),
                })
            })
            .await?;
        if let Some(stuck) = stuck_at.take()
            && let Some(i) = jobs.iter().position(|j| *j == stuck)
        {
            jobs.rotate_left(i + 1);
        }
        let mut next = Next::AwaitWake;
        for job in jobs {
            self.auth.require_fresh_token().await?;
            if self.auth.generation() != session {
                return Ok(Next::AwaitWake);
            }
            let failure = match &job {
                Job::Devices(owed) => self.deliver(own, owed).await?,
                Job::Server(owed) => self.deliver_to_server(owed).await?,
            };
            match failure {
                None | Some(Failure::Refused) => {}
                Some(Failure::Transient) => next = Next::Retry,
                Some(Failure::Unreachable) => {
                    *stuck_at = Some(job);
                    return Ok(Next::Retry);
                }
                Some(Failure::SignedOut) => return Ok(Next::AwaitWake),
            }
        }
        Ok(next)
    }

    async fn deliver_to_server(
        &self,
        owed: &OwedToServer,
    ) -> Result<Option<Failure>, ObscuraError> {
        let result = match owed {
            OwedToServer::PushToken(token) => self.send_push_token(token).await,
            OwedToServer::Upload { attachment_id } => self.upload(attachment_id).await,
        };
        let Err(e) = result else {
            return Ok(None);
        };
        self.log(format!("DELIVERY to the server failed: {e}"));
        let failure = Failure::from(&e);
        if failure == Failure::Refused
            && let OwedToServer::Upload { attachment_id } = owed.clone()
        {
            self.db
                .write_tx(move |ctx| outbox::refuse_upload(ctx, &attachment_id))
                .await?;
        }
        Ok(Some(failure))
    }

    async fn send_push_token(&self, token: &str) -> Result<(), ObscuraError> {
        self.api
            .register_push_token(token, self.push_platform)
            .await?;
        let token = token.to_owned();
        self.db
            .write_tx(move |ctx| outbox::settle_push_token(ctx.conn, &token))
            .await
    }

    async fn upload(&self, attachment_id: &str) -> Result<(), ObscuraError> {
        let id = attachment_id.to_owned();
        let ciphertext = self
            .db
            .read(move |conn| content_store::get_ciphertext(conn, &id))
            .await?;
        let Some(ciphertext) = ciphertext else {
            return Ok(());
        };
        let server_id = self.api.upload_attachment(ciphertext).await?;
        let id = attachment_id.to_owned();
        self.db
            .write_tx(move |ctx| outbox::settle_upload(ctx, &id, &server_id))
            .await
    }

    /// Sends one message and records what became of it. Own devices never raise a push, so an
    /// alerting message goes to them in a request of its own.
    async fn deliver(
        &self,
        own: &Credentials,
        owed: &Owed,
    ) -> Result<Option<Failure>, ObscuraError> {
        let (about, username, now) = (owed.clone(), own.username.clone(), (self.clock)());
        let outgoing = self
            .db
            .read(move |conn| outbox::build(conn, &about, &username, now))
            .await?;
        let Some(outgoing) = outgoing else {
            return Ok(None);
        };
        let silent = !codec::alerts(outgoing.message.payload.as_ref());
        let (peers, own_devices): (Vec<_>, Vec<_>) = outgoing
            .recipients
            .iter()
            .cloned()
            .partition(|user_id| silent || *user_id != own.user_id);
        let mut worst = None;
        for (user_ids, silent) in [(peers, silent), (own_devices, true)] {
            if user_ids.is_empty() {
                continue;
            }
            let (mut sent, mut refused, mut failures) = (Vec::new(), Vec::new(), Vec::new());
            for (user_id, res) in self.sender.send(&user_ids, &outgoing.message, silent).await {
                let Err(e) = res else {
                    sent.push(user_id);
                    continue;
                };
                self.log(format!(
                    "DELIVERY of {} to a recipient failed: {e}",
                    codec::kind(outgoing.message.payload.as_ref()),
                ));
                let failure = Failure::from(&e);
                if failure == Failure::Refused {
                    refused.push(user_id);
                }
                failures.push(failure);
            }
            let reached_any = !sent.is_empty();
            self.settle(owed, &outgoing, sent, refused).await?;
            for failure in failures {
                match failure {
                    Failure::SignedOut => return Ok(Some(failure)),
                    Failure::Unreachable if !reached_any => return Ok(Some(failure)),
                    Failure::Unreachable | Failure::Transient => worst = Some(Failure::Transient),
                    Failure::Refused => worst = worst.or(Some(failure)),
                }
            }
        }
        Ok(worst)
    }

    async fn settle(
        &self,
        owed: &Owed,
        outgoing: &Outgoing,
        sent: Vec<String>,
        refused: Vec<String>,
    ) -> Result<(), ObscuraError> {
        if sent.is_empty() && refused.is_empty() {
            return Ok(());
        }
        let (owed, outgoing) = (owed.clone(), outgoing.clone());
        self.db
            .write_tx(move |ctx| {
                outbox::settle(ctx, &owed, &outgoing, &sent, Outcome::Sent)?;
                outbox::settle(ctx, &owed, &outgoing, &refused, Outcome::Refused)
            })
            .await
    }
}
