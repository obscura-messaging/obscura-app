use rusqlite::{Connection, OptionalExtension, params};

use crate::error::ObscuraError;
use crate::proto::client::{ClientMessage, FriendListSync, client_message::Payload};
use crate::store::device_store;
use crate::store::{DbContext, PostCommitEffect, content_store, identity_store, outbox};
use crate::types::{Friend, FriendStatus, MAX_EPHEMERAL_AGE_MS};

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
    now_ms: i64,
) -> Result<(), ObscuraError> {
    ctx.conn.execute(
        "INSERT OR REPLACE INTO friends (user_id, username, status) VALUES (?1, ?2, ?3)",
        params![user_id, username, status.as_str()],
    )?;
    list_changed(ctx, now_ms)
}

/// Marks a known friend accepted and owes them this account's profile. Repeating it only
/// repeats the profile, which a friend who reset their account needs again.
pub fn accept(ctx: &DbContext<'_>, user_id: &str, now_ms: i64) -> Result<(), ObscuraError> {
    let changed = ctx.conn.execute(
        "UPDATE friends SET status = ?1 WHERE user_id = ?2 AND status != ?1",
        params![FriendStatus::Accepted.as_str(), user_id],
    )?;
    if changed > 0 {
        list_changed(ctx, now_ms)?;
    }
    let own_profile = match device_store::local_user(ctx.conn)? {
        Some(own_user_id) => content_store::get_profile(ctx.conn, &own_user_id)?,
        None => None,
    };
    if let Some(profile) = own_profile {
        outbox::enqueue(
            ctx,
            [&user_id.to_owned()],
            &profile.to_client_message(),
            now_ms + MAX_EPHEMERAL_AGE_MS,
        )?;
    }
    Ok(())
}

pub fn remove(ctx: &DbContext<'_>, user_id: &str, now_ms: i64) -> Result<(), ObscuraError> {
    let changed = ctx
        .conn
        .execute("DELETE FROM friends WHERE user_id = ?1", params![user_id])?;
    if changed > 0 {
        outbox::remove_recipient(ctx, user_id)?;
        list_changed(ctx, now_ms)?;
    }
    Ok(())
}

/// Adopts the primary's list on a linked device.
pub fn replace(ctx: &DbContext<'_>, list: &FriendList) -> Result<(), ObscuraError> {
    for known in get_all(ctx.conn)? {
        if !list.friends.iter().any(|f| f.user_id == known.user_id) {
            outbox::remove_recipient(ctx, &known.user_id)?;
        }
    }
    ctx.conn.execute("DELETE FROM friends", [])?;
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

/// Advances the list's version and, on the primary, owes the new list to the account's other
/// devices. It never expires: nothing else would bring a device that missed it up to date.
fn list_changed(ctx: &DbContext<'_>, now_ms: i64) -> Result<(), ObscuraError> {
    ctx.conn.execute(
        "INSERT INTO friend_list_version (id, version) VALUES (1, 1)
         ON CONFLICT(id) DO UPDATE SET version = version + 1",
        [],
    )?;
    ctx.push_effect(PostCommitEffect::FriendsChanged);
    if !device_store::get_local(ctx.conn)?.is_some_and(|d| d.is_primary()) {
        return Ok(());
    }
    let list = list(ctx.conn)?;
    let message = ClientMessage {
        timestamp: now_ms.max(0) as u64,
        payload: Some(Payload::FriendListSync(FriendListSync {
            version: list.version,
            friends: list.friends.iter().map(Friend::to_proto).collect(),
        })),
    };
    outbox::enqueue(
        ctx,
        &device_store::local_user(ctx.conn)?,
        &message,
        i64::MAX,
    )
}

fn row_to_friend(r: &rusqlite::Row<'_>) -> rusqlite::Result<Friend> {
    let user_id: String = r.get(0)?;
    let username: String = r.get(1)?;
    let status_str: String = r.get(2)?;
    let status = FriendStatus::from_db(&status_str).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            2,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("Invalid friend status: {status_str}"),
            )),
        )
    })?;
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
