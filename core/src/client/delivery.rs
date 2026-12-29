use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::auth::Credentials;
use crate::error::ObscuraError;
use crate::store::outbox::{self, Outcome, Outgoing, Owed};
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

/// Wakes and awaits the client's one delivery worker.
pub(super) struct Delivery {
    passes: watch::Sender<Passes>,
    /// The pass under way. Interrupted, what it has not sent stays owed.
    pub(super) pass: Interruptible,
    retry_base_ms: AtomicU64,
}

impl Default for Delivery {
    fn default() -> Self {
        Self {
            passes: watch::Sender::default(),
            pass: Interruptible::default(),
            retry_base_ms: AtomicU64::new(RETRY_BASE_MS),
        }
    }
}

impl Delivery {
    pub(super) fn wake(&self) {
        self.passes.send_modify(|p| p.requested += 1);
    }

    fn retry_delay(&self, failures: u32) -> Duration {
        let shift = failures.saturating_sub(1).min(MAX_RETRY_SHIFT);
        Duration::from_millis(self.retry_base_ms.load(Ordering::Relaxed) << shift)
    }

    /// Runs a pass per wake, and repeats failed ones with backoff while connected; connecting
    /// wakes it otherwise.
    pub(super) fn spawn_worker(self: Arc<Self>, client: Weak<ObscuraClient>) -> JoinHandle<()> {
        crate::runtime::spawn(async move {
            let mut passes = self.passes.subscribe();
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
                    self.wake();
                } else {
                    failures = 0;
                    let _ = passes.wait_for(Passes::pending).await;
                }
                let requested = passes.borrow().requested;
                let Some(client) = client.upgrade() else {
                    return;
                };
                failures = match client.delivery_pass(&mut stuck_at).await {
                    Next::Retry => failures + 1,
                    Next::AwaitWake => 0,
                };
                drop(client);
                self.passes.send_modify(|p| p.finished = requested);
            }
        })
    }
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

impl ObscuraClient {
    /// Waits up to `limit` for the deliveries already under way or due now. Rows waiting for a
    /// retry or a connection do not hold it up.
    pub async fn wait_for_delivery(&self, limit: Duration) {
        let mut passes = self.delivery.passes.subscribe();
        let _ = tokio::time::timeout(limit, passes.wait_for(|p| !p.pending())).await;
    }

    pub fn set_delivery_retry_base(&self, base: Duration) {
        self.delivery
            .retry_base_ms
            .store(base.as_millis() as u64, Ordering::Relaxed);
    }

    async fn delivery_pass(&self, stuck_at: &mut Option<Owed>) -> Next {
        let pass = self
            .delivery
            .pass
            .run(async {
                let session = self.auth.generation();
                let own = self.auth.require_credentials()?;
                self.deliver_owed(&own, session, stuck_at).await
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
        own: &Credentials,
        session: u64,
        stuck_at: &mut Option<Owed>,
    ) -> Result<Next, ObscuraError> {
        let now = (self.clock)();
        let mut all_owed = self
            .db
            .read(move |conn| outbox::all_owed(conn, now))
            .await?;
        if let Some(stuck) = stuck_at.take()
            && let Some(i) = all_owed.iter().position(|s| *s == stuck)
        {
            all_owed.rotate_left(i + 1);
        }
        let mut next = Next::AwaitWake;
        for owed in all_owed {
            self.require_fresh_token().await?;
            if self.auth.generation() != session {
                return Ok(Next::AwaitWake);
            }
            match self.deliver(own, &owed).await? {
                None | Some(Failure::Refused) => {}
                Some(Failure::Transient) => next = Next::Retry,
                Some(Failure::Unreachable) => {
                    *stuck_at = Some(owed);
                    return Ok(Next::Retry);
                }
                Some(Failure::SignedOut) => return Ok(Next::AwaitWake),
            }
        }
        Ok(next)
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
