use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::network::transport::ObscuraLogger;
use crate::redact::{RedactingLogger, redact};
use crate::runtime::Clock;

const RECENT_LINES: usize = 200;

/// What the client logs: the recent lines the app can show, and the host's own log.
#[derive(Clone)]
pub struct Log {
    recent: Arc<Mutex<VecDeque<String>>>,
    host: Arc<dyn ObscuraLogger>,
    clock: Clock,
}

impl Log {
    pub fn new(host: Arc<dyn ObscuraLogger>, clock: Clock) -> Self {
        Self {
            recent: Arc::new(Mutex::new(VecDeque::with_capacity(RECENT_LINES))),
            host: RedactingLogger::wrap(host),
            clock,
        }
    }

    /// For failures the host logs under a name of their own.
    pub fn host(&self) -> &Arc<dyn ObscuraLogger> {
        &self.host
    }

    /// Newest first.
    pub fn recent(&self) -> Vec<String> {
        let recent = self.recent.lock().unwrap_or_else(|p| p.into_inner());
        recent.iter().cloned().collect()
    }

    pub fn write(&self, message: impl AsRef<str>) {
        let message = redact(message.as_ref());
        let line = format!("[{}] {message}", time_of_day((self.clock)()));
        {
            let mut recent = self.recent.lock().unwrap_or_else(|p| p.into_inner());
            recent.truncate(RECENT_LINES - 1);
            recent.push_front(line);
        }
        self.host.log(message);
    }
}

fn time_of_day(now_ms: i64) -> String {
    let total_millis = now_ms.rem_euclid(86_400_000);
    let hours = total_millis / 3_600_000;
    let minutes = (total_millis % 3_600_000) / 60_000;
    let seconds = (total_millis % 60_000) / 1_000;
    let millis = total_millis % 1_000;
    format!("{hours:02}:{minutes:02}:{seconds:02}.{millis:03}")
}
