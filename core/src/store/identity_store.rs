//! Per-friend identity verification and unacknowledged identity changes.
//!
//! Identity is account-level, so both tables are keyed by user id like `signal_identities`.
//! Verification state is not stored as an enum: it is derived from the key recorded at
//! verification and the current key, so the two can never disagree.

use libsignal_protocol::IdentityKey;
use rusqlite::{Connection, OptionalExtension, params};
use subtle::ConstantTimeEq;

use crate::error::ObscuraError;
use crate::store::signal_store::map_signal_error;
use crate::types::{FriendIdentity, IdentityVerification};

/// The current identity key of `user_id`, if a session with any of their devices was ever set up.
pub fn identity_key(conn: &Connection, user_id: &str) -> Result<Option<IdentityKey>, ObscuraError> {
    let raw: Option<Vec<u8>> = conn
        .query_row(
            "SELECT identity_key FROM signal_identities WHERE user_id = ?1",
            params![user_id],
            |r| r.get(0),
        )
        .optional()?;
    raw.map(|k| IdentityKey::decode(&k).map_err(map_signal_error))
        .transpose()
}

pub fn friend_identity(conn: &Connection, user_id: &str) -> Result<FriendIdentity, ObscuraError> {
    let (current, verified, notice): (Option<Vec<u8>>, Option<Vec<u8>>, bool) = conn.query_row(
        "SELECT
             (SELECT identity_key FROM signal_identities WHERE user_id = ?1),
             (SELECT identity_key FROM verified_identities WHERE user_id = ?1),
             EXISTS(SELECT 1 FROM identity_change_notices WHERE user_id = ?1)",
        params![user_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    Ok(derive(current.as_deref(), verified.as_deref(), notice))
}

/// `current` is the key in `signal_identities`, `verified` the one in `verified_identities`.
pub(crate) fn derive(
    current: Option<&[u8]>,
    verified: Option<&[u8]>,
    notice: bool,
) -> FriendIdentity {
    let verification = match (verified, current) {
        (None, _) => IdentityVerification::Unverified,
        (Some(v), Some(c)) if bool::from(v.ct_eq(c)) => IdentityVerification::Verified,
        (Some(_), _) => IdentityVerification::ChangedSinceVerified,
    };
    FriendIdentity {
        verification,
        unacknowledged_change: notice,
    }
}

/// Records that `user_id`'s identity key was replaced. Called inside the transaction that
/// replaces it, so the notice and the new key commit together.
pub fn record_change(conn: &Connection, user_id: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO identity_change_notices (user_id) VALUES (?1)",
        params![user_id],
    )?;
    Ok(())
}

/// Marks `user_id` verified against their current identity key. Verifying the current key also
/// acknowledges any change that led to it. Returns whether anything changed.
pub fn mark_verified(conn: &Connection, user_id: &str) -> Result<bool, ObscuraError> {
    let key = identity_key(conn, user_id)?
        .ok_or_else(|| ObscuraError::invalid_arg("No identity key is known for this user yet"))?;
    let before = friend_identity(conn, user_id)?;
    conn.execute(
        "INSERT OR REPLACE INTO verified_identities (user_id, identity_key) VALUES (?1, ?2)",
        params![user_id, &key.serialize()[..]],
    )?;
    let acknowledged = acknowledge_change(conn, user_id)?;
    Ok(before.verification != IdentityVerification::Verified || acknowledged)
}

/// Returns whether `user_id` had been verified.
pub fn clear_verified(conn: &Connection, user_id: &str) -> Result<bool, ObscuraError> {
    let deleted = conn.execute(
        "DELETE FROM verified_identities WHERE user_id = ?1",
        params![user_id],
    )?;
    Ok(deleted > 0)
}

/// Returns whether there was an unacknowledged change.
pub fn acknowledge_change(conn: &Connection, user_id: &str) -> Result<bool, ObscuraError> {
    let deleted = conn.execute(
        "DELETE FROM identity_change_notices WHERE user_id = ?1",
        params![user_id],
    )?;
    Ok(deleted > 0)
}
