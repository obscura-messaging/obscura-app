//! What this device still has to deliver: one row per message and recipient, written in the
//! transaction that made it owed.

use prost::Message as _;
use rusqlite::{Connection, Row, params};

use crate::error::ObscuraError;
use crate::proto::client::{ClientMessage, client_message::Payload};
use crate::store::{DbContext, PostCommitEffect, device_store};
use crate::types::EntryModel;

/// Whether the entry in the enclosing row (its `id` and `author_user_id`) is still owed to
/// anyone but the author's own devices.
pub const SENDING: &str = "EXISTS(SELECT 1 FROM outbox
    WHERE key = 'entry:' || id AND recipient_user_id != author_user_id)";

/// Ids inside keys are prefixed because peers choose theirs, and must not name another key.
fn key_of(message: &ClientMessage) -> Result<String, ObscuraError> {
    Ok(match &message.payload {
        Some(Payload::DirectMessage(m)) => entry_key(&m.id),
        Some(Payload::Pix(p)) => entry_key(&p.id),
        Some(Payload::Story(s)) => entry_key(&s.id),
        Some(Payload::SeenReceipt(r)) => format!("seen:{}", r.entry_id),
        Some(Payload::Profile(_)) => "profile".to_owned(),
        Some(Payload::FriendRequest(_) | Payload::FriendAccept(_)) => "handshake".to_owned(),
        Some(Payload::FriendListSync(_)) => "friend_list".to_owned(),
        Some(Payload::TypingSignal(_)) | None => {
            return Err(ObscuraError::invalid_arg("This message is never queued"));
        }
    })
}

fn entry_key(id: &str) -> String {
    format!("entry:{id}")
}

/// Owes `message` to each recipient until `expires_at`, superseding what they are owed under
/// the same key.
pub fn enqueue<'a>(
    ctx: &DbContext<'_>,
    recipients: impl IntoIterator<Item = &'a String>,
    message: &ClientMessage,
    expires_at: i64,
) -> Result<(), ObscuraError> {
    let key = key_of(message)?;
    let payload = message.encode_to_vec();
    let mut insert = ctx.conn.prepare_cached(
        "INSERT OR REPLACE INTO outbox (key, recipient_user_id, payload, expires_at)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    for recipient in recipients {
        insert.execute(params![key, recipient, payload, expires_at])?;
    }
    ctx.push_effect(PostCommitEffect::DeliveryOwed);
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Owed {
    pub message: ClientMessage,
    /// Each recipient with the row that owes it to them, in ascending `seq`.
    pub recipients: Vec<(i64, String)>,
}

/// The first message owed after `cursor`, to every recipient it was queued for together.
pub fn next(conn: &Connection, cursor: i64, now: i64) -> Result<Option<Owed>, ObscuraError> {
    let mut stmt = conn.prepare_cached(
        "SELECT seq, key, recipient_user_id, payload FROM outbox
         WHERE seq > ?1 AND expires_at > ?2 ORDER BY seq",
    )?;
    let mut rows = stmt.query(params![cursor, now])?;
    let Some(first) = rows.next()? else {
        return Ok(None);
    };
    let (key, payload): (String, Vec<u8>) = (first.get(1)?, first.get(3)?);
    let mut recipients = vec![(first.get(0)?, first.get(2)?)];
    while let Some(row) = rows.next()? {
        if row.get_ref(1)?.as_str().ok() != Some(&key)
            || row.get_ref(3)?.as_blob().ok() != Some(&payload)
        {
            break;
        }
        recipients.push((row.get(0)?, row.get(2)?));
    }
    Ok(Some(Owed {
        message: decode(&payload)?,
        recipients,
    }))
}

/// Clears delivered rows by `seq`, so one superseded while it was being sent stays owed.
pub fn settle(ctx: &DbContext<'_>, seqs: &[i64]) -> Result<(), ObscuraError> {
    let mut stmt = ctx.conn.prepare_cached(&format!(
        "DELETE FROM outbox WHERE seq = ?1 RETURNING {REMOVED}"
    ))?;
    let mut removed = Vec::new();
    for seq in seqs {
        removed.extend(
            stmt.query_map(params![seq], to_removed)?
                .collect::<Result<Vec<_>, _>>()?,
        );
    }
    announce_finished(ctx, removed)
}

pub fn remove_recipient(ctx: &DbContext<'_>, user_id: &str) -> Result<(), ObscuraError> {
    let removed = ctx
        .conn
        .prepare(&format!(
            "DELETE FROM outbox WHERE recipient_user_id = ?1 RETURNING {REMOVED}"
        ))?
        .query_map(params![user_id], to_removed)?
        .collect::<Result<Vec<_>, _>>()?;
    announce_finished(ctx, removed)
}

pub fn remove_entry(conn: &Connection, id: &str) -> Result<(), ObscuraError> {
    conn.execute("DELETE FROM outbox WHERE key = ?1", params![entry_key(id)])?;
    Ok(())
}

pub fn remove_expired(conn: &Connection, now: i64) -> Result<usize, ObscuraError> {
    Ok(conn.execute("DELETE FROM outbox WHERE expires_at <= ?1", params![now])?)
}

struct Removed {
    key: String,
    recipient_user_id: String,
    payload: Vec<u8>,
}

const REMOVED: &str = "key, recipient_user_id, payload";

fn to_removed(r: &Row<'_>) -> rusqlite::Result<Removed> {
    Ok(Removed {
        key: r.get(0)?,
        recipient_user_id: r.get(1)?,
        payload: r.get(2)?,
    })
}

/// Reports each entry that `removed` took from sending to not sending.
fn announce_finished(ctx: &DbContext<'_>, mut removed: Vec<Removed>) -> Result<(), ObscuraError> {
    let own_user_id = device_store::local_user(ctx.conn)?.unwrap_or_default();
    removed.retain(|r| r.recipient_user_id != own_user_id);
    removed.sort_by(|a, b| a.key.cmp(&b.key));
    removed.dedup_by(|a, b| a.key == b.key);
    for row in removed {
        let Some(model) = entry_model(&decode(&row.payload)?) else {
            continue;
        };
        let still_sending: bool = ctx.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM outbox WHERE key = ?1 AND recipient_user_id != ?2)",
            params![row.key, own_user_id],
            |r| r.get(0),
        )?;
        if !still_sending {
            ctx.push_effect(PostCommitEffect::EntryDelivered(model));
        }
    }
    Ok(())
}

fn entry_model(message: &ClientMessage) -> Option<EntryModel> {
    match message.payload {
        Some(Payload::DirectMessage(_)) => Some(EntryModel::DirectMessage),
        Some(Payload::Pix(_)) => Some(EntryModel::Pix),
        Some(Payload::Story(_)) => Some(EntryModel::Story),
        _ => None,
    }
}

fn decode(payload: &[u8]) -> Result<ClientMessage, ObscuraError> {
    ClientMessage::decode(payload)
        .map_err(|e| ObscuraError::storage(format!("Undecodable outbox payload: {e}")))
}
