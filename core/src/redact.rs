//! Keeps identifiers out of everything the core logs.
//!
//! The debug log (`ObscuraClient::get_debug_log`) is shown in the app and can
//! be shared by the user, and `ObscuraLogger` lines land in logcat / the system
//! log. Neither may say who talked to whom, so log sites never format user,
//! device, envelope or attachment ids. Error text is the gap: a `{e}` can carry
//! an id the log site never sees, such as libsignal's `ProtocolAddress`
//! (`<device uuid>.1`) or a transport error naming a URL. Every id the core
//! handles in those positions is a UUID, so every line is scrubbed of UUIDs on
//! its way out as a second line of defence.

use std::sync::Arc;

use crate::network::transport::ObscuraLogger;

const UUID_LEN: usize = 36;
const PLACEHOLDER: &str = "<id>";

/// Replaces every hyphenated UUID (`8-4-4-4-12` hex digits, any case) in
/// `message` with `<id>`.
pub fn redact_ids(message: &str) -> String {
    let bytes = message.as_bytes();
    let mut out = String::with_capacity(message.len());
    let mut copied = 0;
    let mut i = 0;
    while i + UUID_LEN <= bytes.len() {
        if is_uuid(&bytes[i..i + UUID_LEN]) {
            // A UUID is all ASCII, so `i` and `i + UUID_LEN` are char boundaries.
            out.push_str(&message[copied..i]);
            out.push_str(PLACEHOLDER);
            i += UUID_LEN;
            copied = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&message[copied..]);
    out
}

fn is_uuid(window: &[u8]) -> bool {
    window.iter().enumerate().all(|(i, b)| match i {
        8 | 13 | 18 | 23 => *b == b'-',
        _ => b.is_ascii_hexdigit(),
    })
}

/// Wraps the host's logger so every string it receives has been through
/// [`redact_ids`], whichever core module logs it.
pub(crate) struct RedactingLogger(Arc<dyn ObscuraLogger>);

impl RedactingLogger {
    pub(crate) fn wrap(inner: Arc<dyn ObscuraLogger>) -> Arc<dyn ObscuraLogger> {
        Arc::new(Self(inner))
    }
}

impl ObscuraLogger for RedactingLogger {
    fn log(&self, message: String) {
        self.0.log(redact_ids(&message));
    }
    fn decrypt_failed(&self, reason: String) {
        self.0.decrypt_failed(redact_ids(&reason));
    }
    fn ack_failed(&self, reason: String) {
        self.0.ack_failed(redact_ids(&reason));
    }
    fn token_refresh_failed(&self, attempt: i32, reason: String) {
        self.0.token_refresh_failed(attempt, redact_ids(&reason));
    }
    fn pre_key_sync_failed(&self, reason: String) {
        self.0.pre_key_sync_failed(redact_ids(&reason));
    }
    fn identity_changed(&self) {
        self.0.identity_changed();
    }
    fn session_establish_failed(&self, reason: String) {
        self.0.session_establish_failed(redact_ids(&reason));
    }
    fn database_error(&self, store: String, operation: String, reason: String) {
        self.0.database_error(store, operation, redact_ids(&reason));
    }
}
