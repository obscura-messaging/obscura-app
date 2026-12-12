use libsignal_protocol::{Fingerprint, IdentityKey};

use crate::error::ObscuraError;
use crate::wire::uuid_codec::uuid_to_bytes;

/// Signal's fingerprint format for service-id identifiers.
const FINGERPRINT_VERSION: u32 = 2;
/// Signal's iteration count. It is part of the format: another count gives another number.
const FINGERPRINT_ITERATIONS: u32 = 5200;

/// The 60-digit safety number between two users, the same from either side.
///
/// Each side is identified by its user id (16 UUID bytes, as Signal uses an ACI's binary
/// form): it is stable for the life of the account and shared by all its devices, like the
/// identity key, whereas usernames are user-chosen and device ids differ per device. An account
/// reset keeps the user id but changes the key, so the number changes exactly when the key does.
pub fn safety_number(
    local_user_id: &str,
    local_key: &IdentityKey,
    remote_user_id: &str,
    remote_key: &IdentityKey,
) -> Result<String, ObscuraError> {
    let fingerprint = Fingerprint::new(
        FINGERPRINT_VERSION,
        FINGERPRINT_ITERATIONS,
        &uuid_to_bytes(local_user_id)?,
        local_key,
        &uuid_to_bytes(remote_user_id)?,
        remote_key,
    )
    .map_err(|e| ObscuraError::protocol(e.to_string()))?;
    fingerprint
        .display_string()
        .map_err(|e| ObscuraError::protocol(e.to_string()))
}
