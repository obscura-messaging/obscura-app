use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::task::JoinHandle;

use crate::crypto::{attachment, prekeys};
use crate::error::ObscuraError;
use crate::lifecycle::{GenericNotice, Lifecycle, Link, PushDrainOutcome};
use crate::network::gateway::{Detached, PendingConnect};
use crate::types::{AuthState, ConnectionState};

use super::{ObscuraClient, append_log};

const PUSH_IDLE_MS: i64 = 500;
const PUSH_RECENT_ACTIVITY_MS: i64 = 10_000;

/// The gateway consequence of a lifecycle transition, taken under the
/// lifecycle lock and applied after it is released.
enum LinkEffect {
    None,
    Connect(PendingConnect),
    Disconnect(Detached),
}

/// Keeps the socket for one push drain; ending it, even by cancellation,
/// releases the socket if nothing else needs it.
struct DrainHold<'a> {
    client: &'a ObscuraClient,
    released: bool,
}

impl<'a> DrainHold<'a> {
    fn start(client: &'a ObscuraClient) -> Self {
        client.lifecycle.update(Lifecycle::drain_started);
        Self {
            client,
            released: false,
        }
    }

    fn finish(mut self) -> Option<GenericNotice> {
        self.release()
    }

    fn release(&mut self) -> Option<GenericNotice> {
        self.released = true;
        let (effect, notice) = self.client.transition_link(Lifecycle::drain_finished);
        drop(self.client.apply_link(effect));
        notice
    }
}

impl Drop for DrainHold<'_> {
    fn drop(&mut self) {
        if !self.released {
            self.release();
        }
    }
}

impl ObscuraClient {
    pub(super) async fn restore_persisted_session_impl(&self) -> bool {
        let _restoring = self.restore_mutex.lock().await;
        match self.auth.restore().await {
            Ok(true) => {}
            Ok(false) => return false,
            Err(e) => {
                self.log(format!("SESSION restore failed: {e}"));
                return false;
            }
        }
        let (effect, ()) = self.transition_link(|lc| (lc.link(), ()));
        if let Some(connecting) = self.apply_link(effect) {
            let _ = connecting.await;
        }
        self.auth_state() == AuthState::Authenticated
    }

    pub(super) fn app_foregrounded_impl(&self) {
        let (effect, ()) = self.transition_link(|lc| (lc.foregrounded(), ()));
        drop(self.apply_link(effect));
    }

    pub(super) fn app_backgrounded_impl(&self) {
        let (effect, ()) = self.transition_link(|lc| (lc.backgrounded(), ()));
        drop(self.apply_link(effect));
    }

    pub(super) async fn drain_for_push_impl(&self, budget_ms: i64) -> PushDrainOutcome {
        let hold = DrainHold::start(self);
        drop(self.restore_mutex.lock().await);
        let processed = if self.auth_state() != AuthState::Authenticated {
            self.log("PUSH drain skipped: not signed in");
            0
        } else {
            match self.process_pending_messages(budget_ms).await {
                Ok(n) => n,
                Err(e) => {
                    self.log(format!("PUSH drain failed: {e}"));
                    0
                }
            }
        };
        PushDrainOutcome {
            processed,
            notice: hold.finish(),
        }
    }

    pub(super) async fn connect_impl(&self) -> Result<(), ObscuraError> {
        self.auth.require_credentials()?;
        if prekeys::is_sync_due(&self.db, (self.clock)()).await? {
            self.request_prekey_sync();
        }
        self.gateway.connect().await?;
        self.log("CONNECTED");
        Ok(())
    }

    pub(super) async fn shutdown_impl(&self) {
        self.shutdown_token.cancel();
        self.cancel_link().await;
        self.gateway.disconnect();
        self.auth.stop_background_tasks();
        self.typing.clear();
        let recv_job = self
            .receive_job
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(j) = recv_job {
            j.abort();
            let _ = j.await;
        }
        let pk_job = self
            .prekey_sync_job
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(j) = pk_job {
            j.abort();
            let _ = j.await;
        }
        let disp_job = self
            .entry_dispatcher_job
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(j) = disp_job {
            j.abort();
            let _ = j.await;
        }
        self.db.shutdown().await;
    }

    pub async fn process_pending_messages(&self, timeout_ms: i64) -> Result<i32, ObscuraError> {
        let _guard = self.drain_mutex.lock().await;
        let start = *self.processed_envelopes_tx.borrow();
        let deadline = (self.clock)().saturating_add(timeout_ms);
        let started_connected = self.connection_state() == ConnectionState::Connected;
        if !started_connected && !self.try_connect().await {
            return Ok(0);
        }
        self.await_idle(deadline).await;
        if started_connected
            && *self.processed_envelopes_tx.borrow() == start
            && (self.clock)() - self.last_processed_at_ms.load(Ordering::SeqCst)
                > PUSH_RECENT_ACTIVITY_MS
        {
            self.log("PUSH nothing drained on a connected socket; reconnecting");
            self.gateway.disconnect();
            if self.try_connect().await {
                self.await_idle(deadline).await;
            }
        }
        let end = *self.processed_envelopes_tx.borrow();
        Ok(end.saturating_sub(start) as i32)
    }

    /// Applies a lifecycle transition and decides its gateway consequence
    /// under one lock, so an opposite transition racing on another thread
    /// can never be overtaken by this one's connect or disconnect.
    fn transition_link<R>(&self, f: impl FnOnce(&mut Lifecycle) -> (Link, R)) -> (LinkEffect, R) {
        self.lifecycle.update(|lc| {
            let (link, out) = f(lc);
            let effect = match link {
                Link::Connect if self.auth_state() == AuthState::Authenticated => {
                    LinkEffect::Connect(self.gateway.begin_connect())
                }
                Link::Connect | Link::Hold => LinkEffect::None,
                Link::Disconnect => LinkEffect::Disconnect(self.gateway.detach()),
            };
            (effect, out)
        })
    }

    /// Runs a transition's foreign side effects outside the lifecycle lock. A
    /// connect runs on its own task, so a cancelled caller cannot strand it.
    fn apply_link(&self, effect: LinkEffect) -> Option<JoinHandle<()>> {
        match effect {
            LinkEffect::None => None,
            LinkEffect::Disconnect(detached) => {
                detached.finish();
                self.log("DISCONNECTED");
                None
            }
            LinkEffect::Connect(mut pending) => {
                pending.announce();
                let db = self.db.clone();
                let auth = Arc::clone(&self.auth);
                let prekey_sync_tx = self.prekey_sync_tx.clone();
                let clock = Arc::clone(&self.clock);
                let debug_log = Arc::clone(&self.debug_log);
                let logger = Arc::clone(&self.logger);
                Some(crate::runtime::spawn(async move {
                    let log = |msg: &str| append_log(&debug_log, &logger, clock(), msg);
                    match prekeys::is_sync_due(&db, clock()).await {
                        Ok(true) if auth.credentials().is_some() => {
                            let _ = prekey_sync_tx.send(());
                        }
                        Ok(_) => {}
                        Err(e) => log(&format!("PREKEYS due check failed: {e}")),
                    }
                    match pending.run().await {
                        Ok(()) => log("CONNECTED"),
                        Err(e) => log(&format!("LIFECYCLE connect failed: {e}")),
                    }
                }))
            }
        }
    }

    async fn try_connect(&self) -> bool {
        match self.connect().await {
            Ok(()) => true,
            Err(e) => {
                self.log(format!("PUSH connect failed: {e}"));
                false
            }
        }
    }

    async fn await_idle(&self, deadline: i64) {
        let mut rx = self.processed_envelopes_tx.subscribe();
        let mut seen = *rx.borrow_and_update();
        loop {
            let remaining = deadline - (self.clock)();
            if remaining <= 0 {
                return;
            }
            let wait_ms = remaining.min(PUSH_IDLE_MS) as u64;
            let changed = tokio::time::timeout(Duration::from_millis(wait_ms), rx.changed()).await;
            match changed {
                Ok(Ok(())) => {
                    let current = *rx.borrow_and_update();
                    if current > seen {
                        seen = current;
                    } else {
                        return;
                    }
                }
                _ => return,
            }
        }
    }

    pub(super) async fn wipe_device_internal(&self, revoke: bool) -> Result<(), ObscuraError> {
        self.end_session(revoke).await?;
        self.db.wipe_all().await?;
        if let Some(ref dir) = self.attachment_cache_dir
            && let Err(e) = attachment::purge_all_cached(dir)
        {
            self.log(format!("WIPE failed to purge attachment cache: {e}"));
        }
        Ok(())
    }

    pub(super) async fn end_session(&self, revoke: bool) -> Result<(), ObscuraError> {
        let end_res = self.auth.end(None, None);
        if self.auth.credentials().is_none() {
            self.gateway.disconnect();
            let _ = self.session_task_mutex.lock().await;
            self.typing.clear();
        }
        let previous = end_res?;
        if revoke && let Some(ref prev) = previous {
            self.auth.revoke(prev).await;
        }
        self.log("SESSION ended");
        Ok(())
    }
}
