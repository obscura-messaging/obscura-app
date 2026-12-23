//! Keeps identifiers and secrets out of everything the core logs.
//!
//! The debug log (`ObscuraClient::get_debug_log`) is shown in the app and can
//! be shared by the user, and `ObscuraLogger` lines land in logcat / the system
//! log. Neither may say who talked to whom or leak auth material, so log sites
//! never format user, device, envelope, attachment ids, or tokens. Error text
//! is the gap: a `{e}` can carry an id or secret the log site never sees, such
//! as libsignal's `ProtocolAddress` (`<device uuid>.1`) or a transport error
//! naming a URL with a `?ticket=` parameter or `Authorization: Bearer ...`
//! header. Every line is scrubbed on its way out as a second line of defence.

use std::sync::Arc;

use crate::network::transport::ObscuraLogger;

const UUID_LEN: usize = 36;
const ID_PLACEHOLDER: &str = "<id>";
const REDACTED_PLACEHOLDER: &str = "<redacted>";

const SENSITIVE_QUERY_KEYS: &[&str] = &[
    "ticket",
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "auth_token",
    "api_key",
    "secret",
];

/// Scrubs sensitive data from a log line in a single pass:
/// - Sensitive URL query/fragment parameter values (`ticket`, `token`,
///   `access_token`, `refresh_token`, etc.) -> `<key>=<redacted>`
/// - `Bearer <token>` (case-insensitive) -> `Bearer <redacted>`
/// - JWTs (`eyJ... . ... . ...`) -> `<redacted>`
/// - Hyphenated UUIDs (`8-4-4-4-12` hex digits, any case) -> `<id>`
pub fn redact(message: &str) -> String {
    let bytes = message.as_bytes();
    let mut out = String::with_capacity(message.len());
    let mut copied = 0;
    let mut i = 0;

    while i < bytes.len() {
        if let Some((prefix_end, val_end)) = match_sensitive_query_param(bytes, i) {
            out.push_str(&message[copied..prefix_end]);
            out.push_str(REDACTED_PLACEHOLDER);
            i = val_end;
            copied = i;
        } else if let Some(end) = match_bearer(bytes, i) {
            out.push_str(&message[copied..i]);
            out.push_str("Bearer ");
            out.push_str(REDACTED_PLACEHOLDER);
            i = end;
            copied = i;
        } else if let Some(end) = match_jwt(bytes, i) {
            out.push_str(&message[copied..i]);
            out.push_str(REDACTED_PLACEHOLDER);
            i = end;
            copied = i;
        } else if i + UUID_LEN <= bytes.len() && is_uuid(&bytes[i..i + UUID_LEN]) {
            // A UUID is all ASCII, so `i` and `i + UUID_LEN` are char boundaries.
            out.push_str(&message[copied..i]);
            out.push_str(ID_PLACEHOLDER);
            i += UUID_LEN;
            copied = i;
        } else {
            i += 1;
        }
    }

    out.push_str(&message[copied..]);
    out
}

/// Replaces every hyphenated UUID (`8-4-4-4-12` hex digits, any case) and
/// sensitive auth secret in `message`.
pub fn redact_ids(message: &str) -> String {
    redact(message)
}

fn match_sensitive_query_param(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    if !matches!(bytes[i], b'?' | b'&' | b'#') {
        return None;
    }
    let rest = &bytes[i + 1..];
    for &key in SENSITIVE_QUERY_KEYS {
        let key_len = key.len();
        if rest.len() > key_len + 1
            && rest[..key_len].eq_ignore_ascii_case(key.as_bytes())
            && rest[key_len] == b'='
        {
            let prefix_end = i + 1 + key_len + 1;
            let val_end = scan_value_end(bytes, prefix_end, is_query_value_terminator);
            if val_end > prefix_end {
                return Some((prefix_end, val_end));
            }
            return None;
        }
    }
    None
}

fn match_bearer(bytes: &[u8], i: usize) -> Option<usize> {
    if i > 0 && is_word_byte(bytes[i - 1]) {
        return None;
    }
    let rest = &bytes[i..];
    if rest.len() < 8 || !rest[..6].eq_ignore_ascii_case(b"bearer") {
        return None;
    }
    if !matches!(rest[6], b' ' | b'\t') {
        return None;
    }
    let mut val_start = i + 7;
    while val_start < bytes.len() && matches!(bytes[val_start], b' ' | b'\t') {
        val_start += 1;
    }
    let val_end = scan_value_end(bytes, val_start, is_bearer_terminator);
    if val_end > val_start {
        Some(val_end)
    } else {
        None
    }
}

fn scan_value_end(bytes: &[u8], val_start: usize, is_terminator: fn(u8) -> bool) -> usize {
    if val_start >= bytes.len() {
        return val_start;
    }
    // Preserve idempotency if the value was already replaced with `<redacted>`.
    let mut pos = if bytes[val_start..].starts_with(REDACTED_PLACEHOLDER.as_bytes()) {
        val_start + REDACTED_PLACEHOLDER.len()
    } else {
        val_start
    };
    while pos < bytes.len() && !is_terminator(bytes[pos]) {
        pos += 1;
    }
    pos
}

fn match_jwt(bytes: &[u8], i: usize) -> Option<usize> {
    if i > 0 && is_base64url(bytes[i - 1]) {
        return None;
    }
    if !bytes[i..].starts_with(b"eyJ") {
        return None;
    }
    let mut pos = i + 3;
    let seg1_start = pos;
    while pos < bytes.len() && is_base64url(bytes[pos]) {
        pos += 1;
    }
    if pos == seg1_start || bytes.get(pos) != Some(&b'.') {
        return None;
    }
    pos += 1;

    let seg2_start = pos;
    while pos < bytes.len() && is_base64url(bytes[pos]) {
        pos += 1;
    }
    if pos == seg2_start || bytes.get(pos) != Some(&b'.') {
        return None;
    }
    pos += 1;

    let seg3_start = pos;
    while pos < bytes.len() && is_base64url(bytes[pos]) {
        pos += 1;
    }
    if pos == seg3_start {
        return None;
    }
    Some(pos)
}

fn is_query_value_terminator(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(
            b,
            b'&' | b'#' | b'"' | b'\'' | b')' | b'>' | b']' | b'}' | b',' | b';'
        )
}

fn is_bearer_terminator(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b')' | b'>' | b']' | b'}' | b',' | b';')
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_base64url(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_uuid(window: &[u8]) -> bool {
    window.iter().enumerate().all(|(i, b)| match i {
        8 | 13 | 18 | 23 => *b == b'-',
        _ => b.is_ascii_hexdigit(),
    })
}

/// Wraps the host's logger so every string it receives has been through
/// [`redact`], whichever core module logs it.
pub(crate) struct RedactingLogger(Arc<dyn ObscuraLogger>);

impl RedactingLogger {
    pub(crate) fn wrap(inner: Arc<dyn ObscuraLogger>) -> Arc<dyn ObscuraLogger> {
        Arc::new(Self(inner))
    }
}

impl ObscuraLogger for RedactingLogger {
    fn log(&self, message: String) {
        self.0.log(redact(&message));
    }
    fn decrypt_failed(&self, reason: String) {
        self.0.decrypt_failed(redact(&reason));
    }
    fn ack_failed(&self, reason: String) {
        self.0.ack_failed(redact(&reason));
    }
    fn token_refresh_failed(&self, attempt: i32, reason: String) {
        self.0.token_refresh_failed(attempt, redact(&reason));
    }
    fn pre_key_sync_failed(&self, reason: String) {
        self.0.pre_key_sync_failed(redact(&reason));
    }
    fn identity_changed(&self) {
        self.0.identity_changed();
    }
    fn session_establish_failed(&self, reason: String) {
        self.0.session_establish_failed(redact(&reason));
    }
    fn database_error(&self, store: String, operation: String, reason: String) {
        self.0.database_error(store, operation, redact(&reason));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_uuids() {
        let lower = "0f8fad5b-d9cb-469f-a165-70867728950e";
        let upper = "7C9E6679-7425-40DE-944B-E07FC1F90AE7";
        assert_eq!(
            redact(&format!("peer {lower} device {upper}.1")),
            "peer <id> device <id>.1"
        );
        assert_eq!(redact(&format!("{lower}{upper}")), "<id><id>");
        assert_eq!(redact_ids(&format!("{lower}{upper}")), "<id><id>");
    }

    #[test]
    fn redacts_bearer_tokens_case_insensitively() {
        assert_eq!(
            redact("Authorization: Bearer super_secret_token-123"),
            "Authorization: Bearer <redacted>"
        );
        assert_eq!(
            redact("header bearer abc.def.ghi failed"),
            "header Bearer <redacted> failed"
        );
        assert_eq!(
            redact("header=\"BEARER tok123\""),
            "header=\"Bearer <redacted>\""
        );
        // Word boundary and empty token are left intact.
        assert_eq!(redact("NonBearer abc"), "NonBearer abc");
        assert_eq!(redact("missing Bearer "), "missing Bearer ");
    }

    #[test]
    fn redacts_jwts() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        assert_eq!(
            redact(&format!("invalid token {jwt} rejected")),
            "invalid token <redacted> rejected"
        );
        assert_eq!(redact(&format!("\"{jwt}\"")), "\"<redacted>\"");
        // Two-segment string is not a JWT.
        let not_jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjMifQ";
        assert_eq!(redact(not_jwt), not_jwt);
    }

    #[test]
    fn redacts_sensitive_query_params() {
        assert_eq!(
            redact("wss://api.obscura.example/v1/gateway?ticket=abc123&foo=1"),
            "wss://api.obscura.example/v1/gateway?ticket=<redacted>&foo=1"
        );
        assert_eq!(
            redact("GET \"https://api.example/auth?foo=1&access_token=sec1&refresh_token=sec2\""),
            "GET \"https://api.example/auth?foo=1&access_token=<redacted>&refresh_token=<redacted>\""
        );
        assert_eq!(
            redact("redirect https://app.example/cb#token=xyz123 failed"),
            "redirect https://app.example/cb#token=<redacted> failed"
        );
        assert_eq!(
            redact("https://api.example/ws?Ticket=MixedCase"),
            "https://api.example/ws?Ticket=<redacted>"
        );
        // Empty value is left intact.
        assert_eq!(
            redact("https://api.example/ws?ticket=&foo=1"),
            "https://api.example/ws?ticket=&foo=1"
        );
    }

    #[test]
    fn redacts_mixed_line_and_is_idempotent() {
        let uuid = "0f8fad5b-d9cb-469f-a165-70867728950e";
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ1c2VyIn0.sig_123-abc";
        let input = format!(
            "sync failed for {uuid} on <wss://host/v1/gateway?ticket=tkt99&v=2> with <Bearer tok-1> and jwt={jwt}"
        );
        let once = redact(&input);
        assert_eq!(
            once,
            "sync failed for <id> on <wss://host/v1/gateway?ticket=<redacted>&v=2> with <Bearer <redacted>> and jwt=<redacted>"
        );
        assert_eq!(redact(&once), once);
    }

    #[test]
    fn leaves_non_sensitive_strings_intact() {
        let cases = [
            "HTTP 503 Service Unavailable (retry after 5s)",
            "WebSocket closed with code 1006: unexpected EOF",
            "https://api.obscura.example/v1/messages?limit=50&cursor=2026",
            "0f8fad5b-d9cb-469f-a165-70867728950 / 0f8fad5bd9cb469fa16570867728950e / ünï",
        ];
        for case in cases {
            assert_eq!(redact(case), case);
        }
    }
}
