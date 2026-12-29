use rusqlite::{Connection, OptionalExtension, params};

use crate::error::ObscuraError;
use crate::store::outbox::{self, Fact};
use crate::store::{
    DbContext, PostCommitEffect, content_store, device_store, identity_store, parsed,
};
use crate::types::{Friend, FriendStatus};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FriendList {
    pub version: u64,
    pub friends: Vec<Friend>,
}

/// Selects the columns `row_to_friend` reads, from `friends f`.
const SELECT_FRIEND: &str =
    "SELECT f.user_id, f.username, f.status, si.identity_key, vi.identity_key,
        EXISTS(SELECT 1 FROM identity_change_notices n WHERE n.user_id = f.user_id)
     FROM friends f
     LEFT JOIN signal_identities si ON si.user_id = f.user_id
     LEFT JOIN verified_identities vi ON vi.user_id = f.user_id";

pub fn get(conn: &Connection, user_id: &str) -> Result<Option<Friend>, ObscuraError> {
    conn.query_row(
        &format!("{SELECT_FRIEND} WHERE f.user_id = ?1"),
        params![user_id],
        row_to_friend,
    )
    .optional()
    .map_err(ObscuraError::from)
}

pub fn get_all(conn: &Connection) -> Result<Vec<Friend>, ObscuraError> {
    let mut stmt = conn.prepare(&format!("{SELECT_FRIEND} ORDER BY f.username, f.user_id"))?;
    let rows = stmt.query_map([], row_to_friend)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(ObscuraError::from)
}

pub fn version(conn: &Connection) -> Result<u64, ObscuraError> {
    let raw: Option<i64> = conn
        .query_row(
            "SELECT version FROM friend_list_version WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw.unwrap_or(0) as u64)
}

pub fn list(conn: &Connection) -> Result<FriendList, ObscuraError> {
    Ok(FriendList {
        version: version(conn)?,
        friends: get_all(conn)?,
    })
}

pub fn accepted_ids(conn: &Connection) -> Result<Vec<String>, ObscuraError> {
    let mut stmt = conn.prepare("SELECT user_id FROM friends WHERE status = ?1")?;
    let rows = stmt.query_map(params![FriendStatus::Accepted.as_str()], |r| r.get(0))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(ObscuraError::from)
}

pub fn is_accepted(conn: &Connection, user_id: &str) -> Result<bool, ObscuraError> {
    Ok(get(conn, user_id)?.is_some_and(|f| f.status == FriendStatus::Accepted))
}

pub fn add(
    ctx: &DbContext<'_>,
    user_id: &str,
    username: &str,
    status: FriendStatus,
) -> Result<(), ObscuraError> {
    ctx.conn.execute(
        "INSERT OR REPLACE INTO friends (user_id, username, status) VALUES (?1, ?2, ?3)",
        params![user_id, username, status.as_str()],
    )?;
    list_changed(ctx)
}

/// Marks a known friend accepted and owes them this account's profile. Repeating it only
/// repeats the profile, which a friend who reset their account needs again.
pub fn accept(ctx: &DbContext<'_>, user_id: &str) -> Result<(), ObscuraError> {
    let changed = ctx.conn.execute(
        "UPDATE friends SET status = ?1 WHERE user_id = ?2 AND status != ?1",
        params![FriendStatus::Accepted.as_str(), user_id],
    )?;
    if changed > 0 {
        list_changed(ctx)?;
    }
    if let Some(own_user_id) = device_store::local_user(ctx.conn)?
        && content_store::get_profile(ctx.conn, &own_user_id)?.is_some()
    {
        outbox::owe_fact(ctx, Fact::Profile, [&user_id.to_owned()])?;
    }
    Ok(())
}

pub fn remove(ctx: &DbContext<'_>, user_id: &str, now: i64) -> Result<(), ObscuraError> {
    if forget(ctx, user_id, now)? {
        list_changed(ctx)?;
    }
    Ok(())
}

/// Drops a friend along with everything that was shared with them. Their devices and sessions
/// stay: whatever they still send can only be acknowledged once it is decrypted.
fn forget(ctx: &DbContext<'_>, user_id: &str, now: i64) -> Result<bool, ObscuraError> {
    let known = ctx
        .conn
        .execute("DELETE FROM friends WHERE user_id = ?1", params![user_id])?
        > 0;
    if known {
        outbox::cancel_recipient(ctx, user_id)?;
        content_store::erase_user(ctx, user_id, now)?;
    }
    Ok(known)
}

/// Adopts the primary's list on a linked device.
pub fn replace(ctx: &DbContext<'_>, list: &FriendList, now: i64) -> Result<(), ObscuraError> {
    for known in get_all(ctx.conn)? {
        if !list.friends.iter().any(|f| f.user_id == known.user_id) {
            forget(ctx, &known.user_id, now)?;
        }
    }
    for f in &list.friends {
        ctx.conn.execute(
            "INSERT OR REPLACE INTO friends (user_id, username, status) VALUES (?1, ?2, ?3)",
            params![f.user_id, f.username, f.status.as_str()],
        )?;
    }
    ctx.conn.execute(
        "INSERT OR REPLACE INTO friend_list_version (id, version) VALUES (1, ?1)",
        params![list.version as i64],
    )?;
    ctx.push_effect(PostCommitEffect::FriendsChanged);
    Ok(())
}

/// Advances the list's version and, on the primary, owes the list to the account's other devices.
fn list_changed(ctx: &DbContext<'_>) -> Result<(), ObscuraError> {
    ctx.conn.execute(
        "INSERT INTO friend_list_version (id, version) VALUES (1, 1)
         ON CONFLICT(id) DO UPDATE SET version = version + 1",
        [],
    )?;
    ctx.push_effect(PostCommitEffect::FriendsChanged);
    if device_store::get_local(ctx.conn)?.is_some_and(|d| d.is_primary()) {
        outbox::owe_fact(ctx, Fact::FriendList, &device_store::local_user(ctx.conn)?)?;
    }
    Ok(())
}

fn row_to_friend(r: &rusqlite::Row<'_>) -> rusqlite::Result<Friend> {
    let user_id: String = r.get(0)?;
    let username: String = r.get(1)?;
    let status = parsed(r, "status", FriendStatus::from_db)?;
    let current: Option<Vec<u8>> = r.get(3)?;
    let verified: Option<Vec<u8>> = r.get(4)?;
    let notice: bool = r.get(5)?;
    Ok(Friend {
        user_id,
        username,
        status,
        identity: identity_store::derive(current.as_deref(), verified.as_deref(), notice),
    })
}
