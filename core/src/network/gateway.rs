use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use prost::Message as _;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use crate::error::ObscuraError;
use crate::network::api::APIClient;
use crate::network::transport::{Transport, WebSocketHandle, WebSocketSink};
use crate::proto::server::{AckMessage, Envelope, WebSocketFrame, web_socket_frame};
use crate::types::ConnectionState;

pub const MAX_QUEUED_ENVELOPES: usize = 1024;

pub type BeforeConnectFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<(), ObscuraError>> + Send>> + Send + Sync>;
pub type StateChangedFn = Arc<dyn Fn(ConnectionState) + Send + Sync>;
pub type LogFn = Arc<dyn Fn(String) + Send + Sync>;

struct PendingAttempt {
    id: u64,
    tx: watch::Sender<Option<Result<(), ObscuraError>>>,
    opened_early: AtomicBool,
}

impl PendingAttempt {
    fn new(id: u64) -> Self {
        let (tx, _) = watch::channel(None);
        Self {
            id,
            tx,
            opened_early: AtomicBool::new(false),
        }
    }

    /// Stores the outcome even when no one is awaiting yet: `await_attempt`
    /// subscribes lazily, and `watch::Sender::send` drops the value when there
    /// are no receivers.
    fn complete(&self, res: Result<(), ObscuraError>) {
        self.tx.send_replace(Some(res));
    }
}

enum ReconnectStep {
    Backoff(JoinHandle<()>),
    Opening {
        attempt: Arc<PendingAttempt>,
        socket: Option<Arc<dyn WebSocketHandle>>,
    },
}

enum GatewayPhase {
    Disconnected,
    Connecting {
        attempt: Arc<PendingAttempt>,
        socket: Option<Arc<dyn WebSocketHandle>>,
    },
    Connected {
        socket: Arc<dyn WebSocketHandle>,
    },
    Reconnecting(ReconnectStep),
}

impl GatewayPhase {
    fn connection_state(&self) -> ConnectionState {
        match self {
            GatewayPhase::Disconnected => ConnectionState::Disconnected,
            GatewayPhase::Connecting { .. } => ConnectionState::Connecting,
            GatewayPhase::Connected { .. } => ConnectionState::Connected,
            GatewayPhase::Reconnecting(_) => ConnectionState::Reconnecting,
        }
    }

    fn pending_attempt(&self) -> Option<&Arc<PendingAttempt>> {
        match self {
            GatewayPhase::Connecting { attempt, .. }
            | GatewayPhase::Reconnecting(ReconnectStep::Opening { attempt, .. }) => Some(attempt),
            GatewayPhase::Disconnected
            | GatewayPhase::Connected { .. }
            | GatewayPhase::Reconnecting(ReconnectStep::Backoff(_)) => None,
        }
    }

    fn socket(&self) -> Option<Arc<dyn WebSocketHandle>> {
        match self {
            GatewayPhase::Connected { socket } => Some(Arc::clone(socket)),
            GatewayPhase::Connecting { socket, .. }
            | GatewayPhase::Reconnecting(ReconnectStep::Opening { socket, .. }) => socket.clone(),
            GatewayPhase::Disconnected | GatewayPhase::Reconnecting(ReconnectStep::Backoff(_)) => {
                None
            }
        }
    }

    fn take_opening_socket(&mut self) -> Option<Arc<dyn WebSocketHandle>> {
        match self {
            GatewayPhase::Connecting { socket, .. }
            | GatewayPhase::Reconnecting(ReconnectStep::Opening { socket, .. }) => socket.take(),
            GatewayPhase::Disconnected
            | GatewayPhase::Connected { .. }
            | GatewayPhase::Reconnecting(ReconnectStep::Backoff(_)) => None,
        }
    }
}

struct State {
    phase: GatewayPhase,
    generation: u64,
    next_attempt_id: u64,
    reconnect_attempts: u32,
    envelopes: VecDeque<Envelope>,
}

pub(crate) struct GatewayInner {
    api: APIClient,
    transport: Arc<dyn Transport>,
    before_connect: BeforeConnectFn,
    on_state_changed: StateChangedFn,
    log: LogFn,
    envelope_notify: Arc<Notify>,
    state: Mutex<State>,
}

#[derive(Clone)]
pub struct Gateway {
    inner: Arc<GatewayInner>,
}

impl Gateway {
    pub fn new(
        api: APIClient,
        transport: Arc<dyn Transport>,
        before_connect: BeforeConnectFn,
        on_state_changed: StateChangedFn,
        log: LogFn,
    ) -> Self {
        Self {
            inner: Arc::new(GatewayInner {
                api,
                transport,
                before_connect,
                on_state_changed,
                log,
                envelope_notify: Arc::new(Notify::new()),
                state: Mutex::new(State {
                    phase: GatewayPhase::Disconnected,
                    generation: 0,
                    next_attempt_id: 0,
                    reconnect_attempts: 0,
                    envelopes: VecDeque::new(),
                }),
            }),
        }
    }

    pub async fn next_envelope(&self) -> Envelope {
        loop {
            let notified = self.inner.envelope_notify.notified();
            {
                let mut st = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(env) = st.envelopes.pop_front() {
                    return env;
                }
            }
            notified.await;
        }
    }

    pub fn state(&self) -> ConnectionState {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .phase
            .connection_state()
    }

    pub async fn connect(&self) -> Result<(), ObscuraError> {
        self.begin_connect().run().await
    }

    pub fn disconnect(&self) {
        self.detach().finish();
    }

    /// Moves to `Connecting` synchronously, so a `detach` taken after this
    /// call returns is ordered after the attempt and cancels it. Listener and
    /// socket side effects wait for [`PendingConnect::run`].
    pub(crate) fn begin_connect(&self) -> PendingConnect {
        self.inner.begin_connect()
    }

    /// Moves to `Disconnected` synchronously; foreign callbacks wait for
    /// [`Detached::finish`], so callers can detach while holding a lock.
    pub(crate) fn detach(&self) -> Detached {
        self.inner.detach()
    }

    pub fn ack(&self, envelope_id: Vec<u8>) -> Result<(), ObscuraError> {
        let socket = {
            let st = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
            st.phase.socket()
        }
        .ok_or_else(|| ObscuraError::connection("Not connected"))?;

        let frame = WebSocketFrame {
            payload: Some(web_socket_frame::Payload::Ack(AckMessage {
                message_ids: vec![envelope_id],
            })),
        };
        socket.send(frame.encode_to_vec())
    }
}

impl GatewayInner {
    fn begin_connect(self: &Arc<Self>) -> PendingConnect {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let (step, state_change) = if matches!(st.phase, GatewayPhase::Connected { .. }) {
            (ConnectStep::AlreadyConnected, None)
        } else if let Some(existing) = st.phase.pending_attempt() {
            (ConnectStep::Join(Arc::clone(existing)), None)
        } else {
            st.next_attempt_id += 1;
            let attempt = Arc::new(PendingAttempt::new(st.next_attempt_id));
            if let GatewayPhase::Reconnecting(ReconnectStep::Backoff(ref job)) = st.phase {
                job.abort();
            }
            let change = transition(
                &mut st,
                GatewayPhase::Connecting {
                    attempt: Arc::clone(&attempt),
                    socket: None,
                },
            );
            (ConnectStep::Own(attempt), change)
        };
        PendingConnect {
            inner: Arc::clone(self),
            step,
            state_change,
        }
    }

    async fn drive(self: &Arc<Self>, attempt: Arc<PendingAttempt>) -> Result<(), ObscuraError> {
        if let Err(e) = self.open_attempt(&attempt).await {
            let (closing, state_change) = {
                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                if st.phase.pending_attempt().map(|p| p.id) == Some(attempt.id) {
                    st.generation += 1;
                    let sock = st.phase.take_opening_socket();
                    let change = transition(&mut st, GatewayPhase::Disconnected);
                    (sock, change)
                } else {
                    (None, None)
                }
            };
            if let Some(sock) = closing {
                sock.close_socket();
            }
            if let Some(new_state) = state_change {
                (self.on_state_changed)(new_state);
            }
            return Err(e);
        }
        await_attempt(&attempt).await
    }

    fn detach(self: &Arc<Self>) -> Detached {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        st.generation += 1;
        st.reconnect_attempts = 0;
        st.envelopes.clear();
        let prev_state = st.phase.connection_state();
        let (socket, attempt, job) =
            match std::mem::replace(&mut st.phase, GatewayPhase::Disconnected) {
                GatewayPhase::Disconnected => (None, None, None),
                GatewayPhase::Connecting { attempt, socket }
                | GatewayPhase::Reconnecting(ReconnectStep::Opening { attempt, socket }) => {
                    (socket, Some(attempt), None)
                }
                GatewayPhase::Connected { socket } => (Some(socket), None, None),
                GatewayPhase::Reconnecting(ReconnectStep::Backoff(job)) => (None, None, Some(job)),
            };
        if let Some(j) = job {
            j.abort();
        }
        let state_change =
            (prev_state != ConnectionState::Disconnected).then_some(ConnectionState::Disconnected);
        Detached {
            inner: Arc::clone(self),
            socket,
            attempt,
            state_change,
        }
    }

    async fn open_attempt(
        self: &Arc<Self>,
        attempt: &Arc<PendingAttempt>,
    ) -> Result<(), ObscuraError> {
        let res: Result<(), ObscuraError> = async {
            (self.before_connect)().await?;
            let ticket = self.api.fetch_gateway_ticket().await?;
            let url = self.api.gateway_url(&ticket);

            let generation = {
                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                if st.phase.pending_attempt().map(|p| p.id) != Some(attempt.id) {
                    return Err(ObscuraError::connection("Disconnected"));
                }
                st.generation += 1;
                st.generation
            };

            let sink = Arc::new(WebSocketSink::new(Arc::downgrade(self), generation));
            let handle = self.transport.open_websocket(url, sink)?;

            let (stale_handle, early_open_change) = {
                let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
                if st.generation != generation
                    || st.phase.pending_attempt().map(|p| p.id) != Some(attempt.id)
                {
                    (Some(handle), None)
                } else if attempt.opened_early.load(Ordering::SeqCst) {
                    st.reconnect_attempts = 0;
                    let change = transition(&mut st, GatewayPhase::Connected { socket: handle });
                    (None, Some(change))
                } else {
                    match &mut st.phase {
                        GatewayPhase::Connecting { socket, .. }
                        | GatewayPhase::Reconnecting(ReconnectStep::Opening { socket, .. }) => {
                            *socket = Some(handle);
                        }
                        _ => {}
                    }
                    (None, None)
                }
            };
            if let Some(h) = stale_handle {
                h.close_socket();
                return Err(ObscuraError::connection("Disconnected"));
            }
            if let Some(change) = early_open_change {
                if let Some(new_state) = change {
                    (self.on_state_changed)(new_state);
                }
                attempt.complete(Ok(()));
            }

            await_attempt(attempt).await
        }
        .await;

        if let Err(ref e) = res {
            attempt.complete(Err(e.clone()));
        }
        res
    }

    pub(crate) fn on_open(self: &Arc<Self>, generation: u64) {
        let (attempt, state_change) = {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if st.generation != generation {
                return;
            }
            let (att, sock) = match &mut st.phase {
                GatewayPhase::Connecting { attempt, socket }
                | GatewayPhase::Reconnecting(ReconnectStep::Opening { attempt, socket }) => {
                    (Arc::clone(attempt), socket.take())
                }
                _ => return,
            };
            let Some(socket) = sock else {
                att.opened_early.store(true, Ordering::SeqCst);
                return;
            };
            st.reconnect_attempts = 0;
            let change = transition(&mut st, GatewayPhase::Connected { socket });
            (att, change)
        };
        if let Some(new_state) = state_change {
            (self.on_state_changed)(new_state);
        }
        attempt.complete(Ok(()));
    }

    pub(crate) fn on_binary(self: &Arc<Self>, generation: u64, bytes: Vec<u8>) {
        if !self.is_current(generation) {
            return;
        }
        let frame = match WebSocketFrame::decode(&bytes[..]) {
            Ok(f) => f,
            Err(e) => {
                (self.log)(format!(
                    "GATEWAY undecodable frame ({} bytes): {e}",
                    bytes.len()
                ));
                self.fail_socket(
                    generation,
                    ObscuraError::protocol("Undecodable gateway frame"),
                );
                return;
            }
        };
        let Some(web_socket_frame::Payload::EnvelopeBatch(batch)) = frame.payload else {
            (self.log)("GATEWAY invalid server frame (not an envelope batch)".to_owned());
            self.fail_socket(
                generation,
                ObscuraError::protocol("Unexpected gateway frame"),
            );
            return;
        };

        let (pushed_any, dropped) = {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if st.generation != generation {
                return;
            }
            let mut pushed = 0usize;
            let mut dropped = 0usize;
            for env in batch.envelopes {
                if st.envelopes.len() < MAX_QUEUED_ENVELOPES {
                    st.envelopes.push_back(env);
                    pushed += 1;
                } else {
                    dropped += 1;
                }
            }
            (pushed > 0, dropped)
        };
        if pushed_any {
            self.envelope_notify.notify_waiters();
        }
        if dropped > 0 {
            (self.log)(format!(
                "GATEWAY envelope queue full ({MAX_QUEUED_ENVELOPES}); dropped {dropped} unacked envelope(s); reconnecting"
            ));
            self.fail_socket(
                generation,
                ObscuraError::connection("Gateway envelope queue full"),
            );
        }
    }

    pub(crate) fn on_text(self: &Arc<Self>, generation: u64, text: String) {
        if !self.is_current(generation) {
            return;
        }
        (self.log)(format!(
            "GATEWAY invalid text frame ({} characters)",
            text.len()
        ));
        self.fail_socket(
            generation,
            ObscuraError::protocol("Gateway sent a text frame"),
        );
    }

    pub(crate) fn on_closed(self: &Arc<Self>, generation: u64, reason: String) {
        let msg = if reason.trim().is_empty() {
            "Gateway closed".to_owned()
        } else {
            reason
        };
        self.ended(generation, ObscuraError::connection(msg), false);
    }

    fn fail_socket(self: &Arc<Self>, generation: u64, err: ObscuraError) {
        self.ended(generation, err, true);
    }

    fn ended(self: &Arc<Self>, generation: u64, cause: ObscuraError, close_socket: bool) {
        let (was_open, old_socket, attempt) = {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if st.generation != generation {
                return;
            }
            st.generation += 1;
            match &mut st.phase {
                GatewayPhase::Connected { socket } => (true, Some(Arc::clone(socket)), None),
                GatewayPhase::Connecting { attempt, socket }
                | GatewayPhase::Reconnecting(ReconnectStep::Opening { attempt, socket }) => {
                    (false, socket.take(), Some(Arc::clone(attempt)))
                }
                GatewayPhase::Disconnected
                | GatewayPhase::Reconnecting(ReconnectStep::Backoff(_)) => (false, None, None),
            }
        };
        if close_socket && let Some(sock) = old_socket {
            sock.close_socket();
        }
        if was_open {
            (self.log)(format!("GATEWAY dropped: {cause}"));
            self.schedule_reconnect();
        } else if let Some(att) = attempt {
            att.complete(Err(cause));
        }
    }

    fn schedule_reconnect(self: &Arc<Self>) {
        let state_change = {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let delay_ms = (1_000u64 << st.reconnect_attempts.min(5)).min(30_000);
            st.reconnect_attempts = st.reconnect_attempts.saturating_add(1);
            let gw = Arc::clone(self);
            let job = crate::runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                let attempt = {
                    let mut st = gw.state.lock().unwrap_or_else(|p| p.into_inner());
                    if !matches!(
                        st.phase,
                        GatewayPhase::Reconnecting(ReconnectStep::Backoff(_))
                    ) {
                        return;
                    }
                    st.next_attempt_id += 1;
                    let att = Arc::new(PendingAttempt::new(st.next_attempt_id));
                    st.phase = GatewayPhase::Reconnecting(ReconnectStep::Opening {
                        attempt: Arc::clone(&att),
                        socket: None,
                    });
                    att
                };
                if let Err(e) = gw.open_attempt(&attempt).await {
                    (gw.log)(format!("GATEWAY reconnect failed: {e}"));
                    let (closing, should_reschedule) = {
                        let mut st = gw.state.lock().unwrap_or_else(|p| p.into_inner());
                        if st.phase.pending_attempt().map(|p| p.id) == Some(attempt.id) {
                            st.generation += 1;
                            (st.phase.take_opening_socket(), true)
                        } else {
                            (None, false)
                        }
                    };
                    if let Some(sock) = closing {
                        sock.close_socket();
                    }
                    if should_reschedule {
                        gw.schedule_reconnect();
                    }
                }
            });
            transition(
                &mut st,
                GatewayPhase::Reconnecting(ReconnectStep::Backoff(job)),
            )
        };
        if let Some(new_state) = state_change {
            (self.on_state_changed)(new_state);
        }
    }

    fn is_current(&self, generation: u64) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .generation
            == generation
    }
}

enum ConnectStep {
    AlreadyConnected,
    Join(Arc<PendingAttempt>),
    Own(Arc<PendingAttempt>),
}

/// A connection attempt already visible as `Connecting`. Dropping it without
/// [`run`](Self::run) would strand that phase, so callers that may be
/// cancelled hand it to a spawned task.
#[must_use = "an owned attempt stays Connecting until it is run"]
pub(crate) struct PendingConnect {
    inner: Arc<GatewayInner>,
    step: ConnectStep,
    state_change: Option<ConnectionState>,
}

impl PendingConnect {
    /// Tells the listener about the move to `Connecting` now, rather than
    /// when [`run`](Self::run) is first polled on another task.
    pub(crate) fn announce(&mut self) {
        if let Some(new_state) = self.state_change.take() {
            (self.inner.on_state_changed)(new_state);
        }
    }

    pub(crate) async fn run(mut self) -> Result<(), ObscuraError> {
        self.announce();
        match self.step {
            ConnectStep::AlreadyConnected => Ok(()),
            ConnectStep::Join(attempt) => await_attempt(&attempt).await,
            ConnectStep::Own(attempt) => self.inner.drive(attempt).await,
        }
    }
}

/// A disconnect already applied to gateway state, with its foreign side
/// effects (attempt waiters, socket close, listener) still to run.
#[must_use = "the socket stays open and listeners unaware until finished"]
pub(crate) struct Detached {
    inner: Arc<GatewayInner>,
    socket: Option<Arc<dyn WebSocketHandle>>,
    attempt: Option<Arc<PendingAttempt>>,
    state_change: Option<ConnectionState>,
}

impl Detached {
    pub(crate) fn finish(self) {
        if let Some(att) = self.attempt {
            att.complete(Err(ObscuraError::connection("Disconnected")));
        }
        if let Some(sock) = self.socket {
            sock.close_socket();
        }
        if let Some(new_state) = self.state_change {
            (self.inner.on_state_changed)(new_state);
        }
    }
}

fn transition(st: &mut State, next: GatewayPhase) -> Option<ConnectionState> {
    let prev_state = st.phase.connection_state();
    let next_state = next.connection_state();
    st.phase = next;
    (prev_state != next_state).then_some(next_state)
}

async fn await_attempt(attempt: &PendingAttempt) -> Result<(), ObscuraError> {
    let mut rx = attempt.tx.subscribe();
    loop {
        if let Some(res) = rx.borrow().clone() {
            return res;
        }
        if rx.changed().await.is_err() {
            return Err(ObscuraError::connection("Disconnected"));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::auth::TokenStatus;
    use crate::network::transport::{HttpRequest, HttpResponse};
    use crate::proto::server::EnvelopeBatch;

    struct TestSocket {
        sink: Arc<WebSocketSink>,
        close_calls: AtomicUsize,
        notify_on_close: bool,
    }

    impl WebSocketHandle for TestSocket {
        fn send(&self, _bytes: Vec<u8>) -> Result<(), ObscuraError> {
            Ok(())
        }

        fn close_socket(&self) {
            self.close_calls.fetch_add(1, Ordering::SeqCst);
            if self.notify_on_close {
                self.sink
                    .on_closed("client close echoed by transport".to_owned());
            }
        }
    }

    struct TestTransport {
        auto_open: AtomicBool,
        notify_on_close: AtomicBool,
        sockets: Mutex<Vec<Arc<TestSocket>>>,
    }

    impl TestTransport {
        fn new(auto_open: bool, notify_on_close: bool) -> Self {
            Self {
                auto_open: AtomicBool::new(auto_open),
                notify_on_close: AtomicBool::new(notify_on_close),
                sockets: Mutex::new(Vec::new()),
            }
        }

        fn sockets(&self) -> Vec<Arc<TestSocket>> {
            self.sockets.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl Transport for TestTransport {
        async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ObscuraError> {
            if request.url.ends_with("/v1/gateway/ticket") {
                return Ok(HttpResponse {
                    status: 200,
                    body: br#"{"ticket":"tkt_test"}"#.to_vec(),
                    retry_after: None,
                });
            }
            Ok(HttpResponse {
                status: 404,
                body: Vec::new(),
                retry_after: None,
            })
        }

        fn open_websocket(
            &self,
            _url: String,
            sink: Arc<WebSocketSink>,
        ) -> Result<Arc<dyn WebSocketHandle>, ObscuraError> {
            let socket = Arc::new(TestSocket {
                sink: Arc::clone(&sink),
                close_calls: AtomicUsize::new(0),
                notify_on_close: self.notify_on_close.load(Ordering::SeqCst),
            });
            self.sockets.lock().unwrap().push(Arc::clone(&socket));
            if self.auto_open.load(Ordering::SeqCst) {
                sink.on_open();
            }
            Ok(socket)
        }
    }

    fn make_gateway(transport: Arc<TestTransport>) -> (Gateway, Arc<Mutex<Vec<ConnectionState>>>) {
        let api = APIClient::new(
            "https://obscura.test",
            transport.clone(),
            Arc::new(|| Box::pin(async { Ok(TokenStatus::Fresh) })),
            Arc::new(|| Some("tok_test".to_owned())),
        );
        let states = Arc::new(Mutex::new(Vec::new()));
        let states_cb = Arc::clone(&states);
        let gw = Gateway::new(
            api,
            transport,
            Arc::new(|| Box::pin(async { Ok(()) })),
            Arc::new(move |s| states_cb.lock().unwrap().push(s)),
            Arc::new(|_| {}),
        );
        (gw, states)
    }

    #[tokio::test]
    async fn disconnect_closes_socket_and_ignores_late_on_closed_without_reconnecting() {
        for notify_on_close in [false, true] {
            let transport = Arc::new(TestTransport::new(true, notify_on_close));
            let (gw, states) = make_gateway(Arc::clone(&transport));

            gw.connect().await.expect("connect should succeed");
            assert_eq!(gw.state(), ConnectionState::Connected);

            let sock = transport.sockets().pop().expect("socket opened");
            gw.disconnect();

            assert_eq!(gw.state(), ConnectionState::Disconnected);
            assert_eq!(sock.close_calls.load(Ordering::SeqCst), 1);

            // Even if a transport fires a late on_closed after disconnect, generation checks
            // must ignore it and never schedule a spurious reconnect.
            sock.sink.on_closed("late close callback".to_owned());
            assert_eq!(gw.state(), ConnectionState::Disconnected);
            assert_eq!(transport.sockets().len(), 1);
            assert_eq!(
                *states.lock().unwrap(),
                vec![
                    ConnectionState::Connecting,
                    ConnectionState::Connected,
                    ConnectionState::Disconnected,
                ]
            );
        }
    }

    #[tokio::test]
    async fn stale_callbacks_from_previous_generation_do_not_affect_new_connection() {
        let transport = Arc::new(TestTransport::new(true, false));
        let (gw, _states) = make_gateway(Arc::clone(&transport));

        gw.connect().await.expect("first connect");
        gw.disconnect();
        gw.connect().await.expect("second connect");
        assert_eq!(gw.state(), ConnectionState::Connected);

        let sockets = transport.sockets();
        assert_eq!(sockets.len(), 2);
        let first = &sockets[0];
        let second = &sockets[1];

        first.sink.on_closed("stale close".to_owned());
        first.sink.on_text("stale text".to_owned());
        first.sink.on_binary(vec![0xff, 0xfe]);

        assert_eq!(gw.state(), ConnectionState::Connected);
        assert_eq!(second.close_calls.load(Ordering::SeqCst), 0);
        gw.disconnect();
    }

    #[tokio::test]
    async fn unexpected_server_close_schedules_reconnect_once_even_on_duplicate_on_closed() {
        let transport = Arc::new(TestTransport::new(true, false));
        let (gw, states) = make_gateway(Arc::clone(&transport));

        gw.connect().await.expect("connect");
        let sock = transport.sockets().pop().expect("socket opened");

        sock.sink.on_closed("server closed".to_owned());
        sock.sink.on_closed("duplicate close".to_owned());

        assert_eq!(gw.state(), ConnectionState::Reconnecting);
        assert_eq!(
            *states.lock().unwrap(),
            vec![
                ConnectionState::Connecting,
                ConnectionState::Connected,
                ConnectionState::Reconnecting,
            ]
        );
        // Server-initiated close must not call close_socket() back on the already-closed handle.
        assert_eq!(sock.close_calls.load(Ordering::SeqCst), 0);

        gw.disconnect();
        assert_eq!(gw.state(), ConnectionState::Disconnected);
    }

    #[tokio::test]
    async fn disconnect_during_opening_closes_socket_and_fails_connect() {
        let transport = Arc::new(TestTransport::new(false, false));
        let (gw, _states) = make_gateway(Arc::clone(&transport));

        let gw_connect = gw.clone();
        let connect_task = tokio::spawn(async move { gw_connect.connect().await });

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while transport.sockets().is_empty() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for open_websocket"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let sock = transport.sockets().pop().expect("opening socket");

        gw.disconnect();

        let err = connect_task
            .await
            .expect("join")
            .expect_err("connect should fail after disconnect");
        assert!(matches!(err, ObscuraError::ConnectionFailed { .. }));
        assert_eq!(gw.state(), ConnectionState::Disconnected);
        assert_eq!(sock.close_calls.load(Ordering::SeqCst), 1);

        // Late on_open or on_closed on the cancelled attempt must be ignored.
        sock.sink.on_open();
        sock.sink.on_closed("late close".to_owned());
        assert_eq!(gw.state(), ConnectionState::Disconnected);
    }

    struct DummyTransport;

    #[async_trait::async_trait]
    impl Transport for DummyTransport {
        async fn execute(&self, _request: HttpRequest) -> Result<HttpResponse, ObscuraError> {
            Err(ObscuraError::connection("unused"))
        }

        fn open_websocket(
            &self,
            _url: String,
            _sink: Arc<WebSocketSink>,
        ) -> Result<Arc<dyn WebSocketHandle>, ObscuraError> {
            Err(ObscuraError::connection("unused"))
        }
    }

    struct MockSocket {
        closed: AtomicUsize,
    }

    impl MockSocket {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                closed: AtomicUsize::new(0),
            })
        }
    }

    impl WebSocketHandle for MockSocket {
        fn send(&self, _bytes: Vec<u8>) -> Result<(), ObscuraError> {
            Ok(())
        }

        fn close_socket(&self) {
            self.closed.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn make_envelope(id: usize) -> Envelope {
        Envelope {
            id: id.to_be_bytes().to_vec(),
            ..Default::default()
        }
    }

    fn make_batch_frame(envelopes: Vec<Envelope>) -> Vec<u8> {
        WebSocketFrame {
            payload: Some(web_socket_frame::Payload::EnvelopeBatch(EnvelopeBatch {
                envelopes,
            })),
        }
        .encode_to_vec()
    }

    #[tokio::test]
    async fn envelope_queue_caps_at_limit_and_drops_overflow_without_acking() {
        let transport: Arc<dyn Transport> = Arc::new(DummyTransport);
        let api = APIClient::new(
            "https://example.test",
            Arc::clone(&transport),
            Arc::new(|| Box::pin(async { Ok(TokenStatus::Rejected) })),
            Arc::new(|| None),
        );
        let logs = Arc::new(Mutex::new(Vec::<String>::new()));
        let logs_for_cb = Arc::clone(&logs);
        let states = Arc::new(Mutex::new(Vec::<ConnectionState>::new()));
        let states_for_cb = Arc::clone(&states);
        let gateway = Gateway::new(
            api,
            transport,
            Arc::new(|| Box::pin(async { Ok(()) })),
            Arc::new(move |state| {
                states_for_cb.lock().unwrap().push(state);
            }),
            Arc::new(move |msg| {
                logs_for_cb.lock().unwrap().push(msg);
            }),
        );

        let socket = MockSocket::new();
        let generation = {
            let mut st = gateway.inner.state.lock().unwrap();
            st.generation = 1;
            st.phase = GatewayPhase::Connected {
                socket: Arc::clone(&socket) as Arc<dyn WebSocketHandle>,
            };
            st.generation
        };

        let overflow = 5;
        let batch: Vec<Envelope> = (0..(MAX_QUEUED_ENVELOPES + overflow))
            .map(make_envelope)
            .collect();
        gateway.inner.on_binary(generation, make_batch_frame(batch));

        {
            let st = gateway.inner.state.lock().unwrap();
            assert_eq!(st.envelopes.len(), MAX_QUEUED_ENVELOPES);
            assert!(st.generation > generation);
        }
        assert_eq!(socket.closed.load(Ordering::SeqCst), 1);
        assert_eq!(gateway.state(), ConnectionState::Reconnecting);
        assert_eq!(*states.lock().unwrap(), vec![ConnectionState::Reconnecting]);

        // Late on_closed from the closed socket must not double-notify.
        gateway
            .inner
            .on_closed(generation, "closed by client".to_owned());
        assert_eq!(*states.lock().unwrap(), vec![ConnectionState::Reconnecting]);

        {
            let recorded = logs.lock().unwrap();
            assert!(
                recorded
                    .iter()
                    .any(|msg| msg.contains("dropped 5 unacked envelope(s)"))
            );
        }

        // First MAX_QUEUED_ENVELOPES are preserved in FIFO order.
        for i in 0..MAX_QUEUED_ENVELOPES {
            let env = gateway.next_envelope().await;
            assert_eq!(env.id, i.to_be_bytes().to_vec());
        }

        // Frames from the stale closed generation are ignored.
        let stale = make_envelope(88_888);
        gateway
            .inner
            .on_binary(generation, make_batch_frame(vec![stale]));
        assert!(gateway.inner.state.lock().unwrap().envelopes.is_empty());

        // Once reconnected on a new generation, new envelopes are accepted again.
        let new_generation = {
            let mut st = gateway.inner.state.lock().unwrap();
            if let GatewayPhase::Reconnecting(ReconnectStep::Backoff(ref job)) = st.phase {
                job.abort();
            }
            st.phase = GatewayPhase::Connected {
                socket: MockSocket::new(),
            };
            st.generation
        };
        let extra = make_envelope(99_999);
        gateway
            .inner
            .on_binary(new_generation, make_batch_frame(vec![extra.clone()]));
        let received = gateway.next_envelope().await;
        assert_eq!(received.id, extra.id);

        gateway.disconnect();
    }
}
