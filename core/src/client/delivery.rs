use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, Notify, watch};
use tokio::task::JoinHandle;

use crate::error::ObscuraError;
use crate::messaging::sender::is_silent;
use crate::store::outbox::{self, Owed};
use crate::types::ConnectionState;
use crate::wire::codec;

use super::ObscuraClient;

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

/// Wakes, interrupts and awaits the client's one delivery worker.
pub(super) struct Delivery {
    passes: watch::Sender<Passes>,
    running: AsyncMutex<()>,
    interrupted: Notify,
    retry_base_ms: AtomicU64,
}

impl Default for Delivery {
    fn default() -> Self {
        Self {
            passes: watch::Sender::default(),
            running: AsyncMutex::default(),
            interrupted: Notify::new(),
            retry_base_ms: AtomicU64::new(RETRY_BASE_MS),
        }
    }
}

impl Delivery {
    pub(super) fn wake(&self) {
        self.passes.send_modify(|p| p.requested += 1);
    }

    /// Cancels the running pass and waits until it has stopped. Its unsent rows stay owed.
    pub(super) async fn interrupt(&self) {
        self.interrupted.notify_waiters();
        drop(self.running.lock().await);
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
            let mut cursor = 0;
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
                failures = match client.delivery_pass(&mut cursor).await {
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
    pub async fn finish_delivery(&self, limit: Duration) {
        let mut passes = self.delivery.passes.subscribe();
        let _ = tokio::time::timeout(limit, passes.wait_for(|p| !p.pending())).await;
    }

    pub fn set_delivery_retry_base(&self, base: Duration) {
        self.delivery
            .retry_base_ms
            .store(base.as_millis() as u64, Ordering::Relaxed);
    }

    async fn delivery_pass(&self, cursor: &mut i64) -> Next {
        let _running = self.delivery.running.lock().await;
        // Registered before the session is read: ending a session interrupts after clearing it.
        let interrupted = self.delivery.interrupted.notified();
        tokio::pin!(interrupted);
        interrupted.as_mut().enable();
        let session = self.auth.generation();
        let Some(own) = self.auth.credentials() else {
            return Next::AwaitWake;
        };
        tokio::select! {
            biased;
            () = interrupted => Next::AwaitWake,
            res = self.deliver_owed(&own.user_id, session, cursor) => match res {
                Ok(next) => next,
                Err(ObscuraError::NotAuthenticated) => Next::AwaitWake,
                Err(e) => {
                    self.log(format!("DELIVERY interrupted: {e}"));
                    Next::Retry
                }
            },
        }
    }

    /// Tries everything owed once, oldest first. A pass cut short by an unreachable server
    /// leaves `cursor` where it stopped, so the next one starts with the messages behind it.
    async fn deliver_owed(
        &self,
        own_user_id: &str,
        session: u64,
        cursor: &mut i64,
    ) -> Result<Next, ObscuraError> {
        let resumed_at = *cursor;
        let mut wrapped = resumed_at == 0;
        let mut next = Next::AwaitWake;
        loop {
            let (after, now) = (*cursor, (self.clock)());
            let owed = self
                .db
                .read(move |conn| outbox::next(conn, after, now))
                .await?;
            let Some(owed) = owed else {
                *cursor = 0;
                if wrapped {
                    return Ok(next);
                }
                wrapped = true;
                continue;
            };
            if wrapped && resumed_at > 0 && owed.recipients[0].0 > resumed_at {
                *cursor = 0;
                return Ok(next);
            }
            *cursor = owed.recipients[owed.recipients.len() - 1].0;

            self.require_fresh_token().await?;
            if self.auth.generation() != session {
                return Ok(Next::AwaitWake);
            }
            match self.deliver(own_user_id, owed).await? {
                None | Some(Failure::Refused) => {}
                Some(Failure::Transient) => next = Next::Retry,
                Some(Failure::Unreachable) => return Ok(Next::Retry),
                Some(Failure::SignedOut) => return Ok(Next::AwaitWake),
            }
        }
    }

    /// Sends one message and clears the rows of recipients who have it. Own devices never
    /// raise a push, so an alerting message goes to them in a request of its own.
    async fn deliver(
        &self,
        own_user_id: &str,
        owed: Owed,
    ) -> Result<Option<Failure>, ObscuraError> {
        let Owed {
            message,
            recipients,
        } = owed;
        let silent = is_silent(&message);
        let (peers, own): (Vec<_>, Vec<_>) = recipients
            .into_iter()
            .partition(|(_, user_id)| silent || user_id != own_user_id);
        let mut worst = None;
        for (rows, silent) in [(peers, silent), (own, true)] {
            if rows.is_empty() {
                continue;
            }
            let user_ids: Vec<String> = rows.iter().map(|(_, user_id)| user_id.clone()).collect();
            let results = self.sender.send(&user_ids, &message, silent).await;
            let (delivered, failed): (Vec<_>, Vec<_>) =
                results.into_iter().partition(|(_, res)| res.is_ok());

            let settled: Vec<i64> = rows
                .into_iter()
                .filter(|(_, user_id)| delivered.iter().any(|(u, _)| u == user_id))
                .map(|(seq, _)| seq)
                .collect();
            let reached_any = !settled.is_empty();
            if reached_any {
                self.db
                    .write_tx(move |ctx| outbox::settle(ctx, &settled))
                    .await?;
            }

            let errors: Vec<ObscuraError> = failed
                .into_iter()
                .filter_map(|(_, res)| res.err())
                .collect();
            let Some(first) = errors.first() else {
                continue;
            };
            self.log(format!(
                "DELIVERY of {} failed for {} of {} recipients: {first}",
                codec::kind(message.payload.as_ref()),
                errors.len(),
                user_ids.len(),
            ));
            for failure in errors.iter().map(Failure::from) {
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
}
