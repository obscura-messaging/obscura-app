use std::sync::LazyLock;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, Row, ToSql, params};

use crate::entry::{Entry, EntryBody, EntryKind, StoredEntry};
use crate::error::ObscuraError;
use crate::store::outbox::{self, DELIVERY_STATUS};
use crate::store::{DbContext, parsed};
use crate::types::{
    ClientEvent, ContentKind, ConversationItem, DeliveryStatus, MAX_EPHEMERAL_AGE_MS, MediaType,
    ProfileItem, StoredAttachment, StoryItem,
};

static SELECT_ENTRY: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT e.*, a.server_id, a.content_key, a.nonce, a.media_type, {DELIVERY_STATUS} AS delivery
         FROM entries e LEFT JOIN attachments a ON a.id = e.attachment_id"
    )
});

const UNUSED_ATTACHMENT: &str = "NOT EXISTS (SELECT 1 FROM entries WHERE attachment_id = a.id)";

pub fn contains_envelope(conn: &Connection, envelope_id: &str) -> Result<bool, ObscuraError> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM processed_envelopes WHERE envelope_id = ?1)",
        params![envelope_id],
        |r| r.get(0),
    )
    .map_err(ObscuraError::from)
}

pub fn record_envelope(
    conn: &Connection,
    envelope_id: &str,
    now_ms: i64,
) -> Result<bool, ObscuraError> {
    conn.execute(
        "INSERT OR IGNORE INTO processed_envelopes (envelope_id, received_at) VALUES (?1, ?2)",
        params![envelope_id, now_ms],
    )
    .map(|rows| rows > 0)
    .map_err(ObscuraError::from)
}

/// Stores an entry and returns its local id; `None` if it is known or was erased.
pub fn insert_entry(conn: &Connection, entry: &Entry) -> Result<Option<i64>, ObscuraError> {
    let (peer_user_id, viewed_at, content, caption_meta, display_duration, attachment) =
        match &entry.body {
            EntryBody::Message {
                peer_user_id,
                viewed_at,
                text,
            } => (Some(peer_user_id), viewed_at, Some(text), None, None, None),
            EntryBody::Pix {
                peer_user_id,
                viewed_at,
                attachment,
                caption,
                caption_meta,
                display_duration,
            } => (
                Some(peer_user_id),
                viewed_at,
                caption.as_ref(),
                caption_meta.as_ref(),
                Some(display_duration),
                Some(attachment),
            ),
            EntryBody::Story {
                content,
                attachment,
                caption_meta,
            } => (
                None,
                &None,
                Some(content),
                caption_meta.as_ref(),
                None,
                attachment.as_ref(),
            ),
        };
    let known: bool = conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM entries WHERE author_user_id = ?1 AND wire_id = ?2)
                 OR EXISTS (SELECT 1 FROM erased_entries WHERE author_user_id = ?1 AND wire_id = ?2)",
        )?
        .query_row(params![entry.author_user_id, entry.wire_id], |r| r.get(0))?;
    if known {
        return Ok(None);
    }
    // One that is not uploaded yet was stored when its upload became owed.
    if let Some(attachment) = attachment
        && attachment.server_id.is_some()
    {
        insert_attachment(conn, attachment, None)?;
    }
    conn.prepare_cached(
        "INSERT INTO entries (
            author_user_id, wire_id, kind, peer_user_id, sent_at, viewed_at, content,
            caption_meta, display_duration, attachment_id
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         RETURNING id",
    )?
    .query_row(
        params![
            entry.author_user_id,
            entry.wire_id,
            entry.body.kind().as_str(),
            peer_user_id,
            entry.sent_at,
            viewed_at,
            content,
            caption_meta,
            display_duration,
            attachment.map(|a| &a.id),
        ],
        |r| r.get(0),
    )
    .map(Some)
    .map_err(ObscuraError::from)
}

/// `ciphertext` is what to upload, for an attachment without a `server_id`.
pub fn insert_attachment(
    conn: &Connection,
    attachment: &StoredAttachment,
    ciphertext: Option<&[u8]>,
) -> Result<(), ObscuraError> {
    conn.prepare_cached(
        "INSERT INTO attachments (id, server_id, content_key, nonce, media_type, ciphertext)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?
    .execute(params![
        attachment.id,
        attachment.server_id,
        attachment.content_key,
        attachment.nonce,
        attachment.media_type.as_str(),
        ciphertext,
    ])?;
    Ok(())
}

/// Conversation entries still live at `now_ms`, oldest first.
pub fn get_conversation_items(
    conn: &Connection,
    now_ms: i64,
) -> Result<Vec<ConversationItem>, ObscuraError> {
    let entries = live_entries(conn, now_ms, "kind != 'story'")?;
    Ok(entries
        .into_iter()
        .filter_map(StoredEntry::into_conversation)
        .collect())
}

/// Stories still live at `now_ms`, oldest first.
pub fn get_stories(conn: &Connection, now_ms: i64) -> Result<Vec<StoryItem>, ObscuraError> {
    let entries = live_entries(conn, now_ms, "kind = 'story'")?;
    Ok(entries
        .into_iter()
        .filter_map(StoredEntry::into_story)
        .collect())
}

pub fn get_entries(conn: &Connection, now_ms: i64) -> Result<Vec<StoredEntry>, ObscuraError> {
    live_entries(conn, now_ms, "TRUE")
}

fn live_entries(
    conn: &Connection,
    now_ms: i64,
    filter: &str,
) -> Result<Vec<StoredEntry>, ObscuraError> {
    conn.prepare_cached(&format!(
        "{} WHERE expires_at > ?1 AND {filter} ORDER BY sent_at, wire_id",
        *SELECT_ENTRY
    ))?
    .query_map(params![now_ms], row_to_entry)?
    .collect::<Result<Vec<_>, _>>()
    .map_err(ObscuraError::from)
}

pub fn get_entry(
    conn: &Connection,
    id: i64,
    now_ms: i64,
) -> Result<Option<StoredEntry>, ObscuraError> {
    conn.prepare_cached(&format!(
        "{} WHERE e.id = ?1 AND expires_at > ?2",
        *SELECT_ENTRY
    ))?
    .query_row(params![id, now_ms], row_to_entry)
    .optional()
    .map_err(ObscuraError::from)
}

/// Marks an entry from somebody else viewed, returning its author and wire id the first time.
pub fn mark_seen(
    conn: &Connection,
    id: i64,
    own_user_id: &str,
    now_ms: i64,
) -> Result<Option<(String, String)>, ObscuraError> {
    conn.query_row(
        "UPDATE entries SET viewed_at = ?1
         WHERE id = ?2 AND author_user_id != ?3 AND kind != 'story' AND viewed_at IS NULL
         RETURNING author_user_id, wire_id",
        params![now_ms, id, own_user_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .map_err(ObscuraError::from)
}

/// Applies a receipt for an entry exchanged with `peer_user_id`; `false` if it changed nothing.
pub fn apply_receipt(
    conn: &Connection,
    author_user_id: &str,
    wire_id: &str,
    peer_user_id: &str,
    viewed_at: i64,
) -> Result<bool, ObscuraError> {
    let changed = conn.execute(
        "UPDATE entries SET viewed_at = ?1
         WHERE author_user_id = ?2 AND wire_id = ?3 AND peer_user_id = ?4 AND viewed_at IS NULL",
        params![viewed_at, author_user_id, wire_id, peer_user_id],
    )?;
    Ok(changed > 0)
}

pub fn get_attachment(
    conn: &Connection,
    entry_id: i64,
    now_ms: i64,
) -> Result<Option<StoredAttachment>, ObscuraError> {
    let attachment = conn
        .query_row(
            "SELECT a.id AS attachment_id, server_id, content_key, nonce, media_type
             FROM entries e JOIN attachments a ON a.id = e.attachment_id
             WHERE e.id = ?1 AND expires_at > ?2",
            params![entry_id, now_ms],
            row_to_attachment,
        )
        .optional()?;
    Ok(attachment.flatten())
}

/// What is still to be uploaded of an attachment; `None` once it is on the server.
pub fn get_ciphertext(conn: &Connection, id: &str) -> Result<Option<Vec<u8>>, ObscuraError> {
    let ciphertext = conn
        .prepare_cached("SELECT ciphertext FROM attachments WHERE id = ?1")?
        .query_row(params![id], |r| r.get(0))
        .optional()?;
    Ok(ciphertext.flatten())
}

pub fn get_profile(conn: &Connection, user_id: &str) -> Result<Option<ProfileItem>, ObscuraError> {
    conn.query_row(
        "SELECT user_id, author_device_id, updated_at, display_name, bio
         FROM profiles WHERE user_id = ?1",
        params![user_id],
        row_to_profile,
    )
    .optional()
    .map_err(ObscuraError::from)
}

pub fn upsert_profile_if_newer(
    conn: &Connection,
    item: &ProfileItem,
) -> Result<bool, ObscuraError> {
    let existing = get_profile(conn, &item.user_id)?;
    let wins = match existing {
        None => true,
        Some(ref ex) => {
            item.updated_at > ex.updated_at
                || (item.updated_at == ex.updated_at && item.author_device_id > ex.author_device_id)
        }
    };
    if wins {
        insert_profile(conn, item)?;
    }
    Ok(wins)
}

pub fn insert_profile(conn: &Connection, item: &ProfileItem) -> Result<(), ObscuraError> {
    conn.execute(
        "INSERT OR REPLACE INTO profiles (
            user_id, author_device_id, updated_at, display_name, bio
        ) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            item.user_id,
            item.author_device_id,
            item.updated_at,
            item.display_name,
            item.bio,
        ],
    )?;
    Ok(())
}

pub fn get_profiles(conn: &Connection) -> Result<Vec<ProfileItem>, ObscuraError> {
    let mut stmt = conn.prepare(
        "SELECT user_id, author_device_id, updated_at, display_name, bio
         FROM profiles ORDER BY user_id ASC",
    )?;
    let rows = stmt.query_map([], row_to_profile)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(ObscuraError::from)
}

/// Erases what has expired and returns the attachments no entry uses any more. Each stays known
/// until its cached file is gone.
pub fn sweep_expired_in_tx(ctx: &DbContext<'_>, now: i64) -> Result<Vec<String>, ObscuraError> {
    erase_entries(ctx, now, "expires_at <= ?1", params![now])?;
    outbox::remove_expired_receipts(ctx.conn, now)?;

    let retained_since = now - MAX_EPHEMERAL_AGE_MS;
    ctx.conn.execute(
        "DELETE FROM erased_entries WHERE erased_at <= ?1",
        params![retained_since],
    )?;
    ctx.conn.execute(
        "DELETE FROM processed_envelopes WHERE received_at <= ?1",
        params![retained_since],
    )?;

    ctx.conn
        .prepare(&format!(
            "SELECT id FROM attachments a WHERE {UNUSED_ATTACHMENT} ORDER BY id"
        ))?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()
        .map_err(ObscuraError::from)
}

/// Erases the conversation with a user, their stories and their profile.
pub fn erase_user(ctx: &DbContext<'_>, user_id: &str, now: i64) -> Result<(), ObscuraError> {
    erase_entries(
        ctx,
        now,
        "?1 IN (peer_user_id, author_user_id)",
        params![user_id],
    )?;
    let profiles = ctx
        .conn
        .execute("DELETE FROM profiles WHERE user_id = ?1", params![user_id])?;
    if profiles > 0 {
        ctx.push_event(ClientEvent::ContentErased {
            kind: ContentKind::Profile,
        });
    }
    Ok(())
}

/// Erases the entries matching `condition`, leaving tombstones so that no late copy returns.
fn erase_entries(
    ctx: &DbContext<'_>,
    now: i64,
    condition: &str,
    params: &[&dyn ToSql],
) -> Result<(), ObscuraError> {
    let erased: Vec<(String, String, EntryKind)> = ctx
        .conn
        .prepare(&format!(
            "DELETE FROM entries WHERE {condition} RETURNING author_user_id, wire_id, kind"
        ))?
        .query_map(params, |r| {
            Ok((r.get(0)?, r.get(1)?, parsed(r, "kind", EntryKind::parse)?))
        })?
        .collect::<Result<_, _>>()?;
    let mut tombstone = ctx.conn.prepare_cached(
        "INSERT INTO erased_entries (author_user_id, wire_id, erased_at) VALUES (?1, ?2, ?3)",
    )?;
    for (author_user_id, wire_id, _) in &erased {
        tombstone.execute(params![author_user_id, wire_id, now])?;
    }
    for kind in EntryKind::ALL {
        if erased.iter().any(|(_, _, k)| *k == kind) {
            ctx.push_event(ClientEvent::ContentErased {
                kind: kind.content_kind(),
            });
        }
    }
    Ok(())
}

pub fn remove_unused_attachment(conn: &Connection, id: &str) -> Result<(), ObscuraError> {
    conn.execute(
        &format!("DELETE FROM attachments AS a WHERE id = ?1 AND {UNUSED_ATTACHMENT}"),
        params![id],
    )?;
    Ok(())
}

fn row_to_attachment(r: &Row<'_>) -> rusqlite::Result<Option<StoredAttachment>> {
    let Some(id) = r.get("attachment_id")? else {
        return Ok(None);
    };
    Ok(Some(StoredAttachment {
        id,
        server_id: r.get("server_id")?,
        content_key: r.get("content_key")?,
        nonce: r.get("nonce")?,
        media_type: parsed(r, "media_type", |v| MediaType::from_wire(v).ok())?,
    }))
}

fn row_to_entry(r: &Row<'_>) -> rusqlite::Result<StoredEntry> {
    let body = match parsed(r, "kind", EntryKind::parse)? {
        EntryKind::Message => EntryBody::Message {
            peer_user_id: r.get("peer_user_id")?,
            viewed_at: r.get("viewed_at")?,
            text: r.get("content")?,
        },
        EntryKind::Pix => EntryBody::Pix {
            peer_user_id: r.get("peer_user_id")?,
            viewed_at: r.get("viewed_at")?,
            attachment: row_to_attachment(r)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?,
            caption: r.get("content")?,
            caption_meta: r.get("caption_meta")?,
            display_duration: r.get("display_duration")?,
        },
        EntryKind::Story => EntryBody::Story {
            content: r.get("content")?,
            attachment: row_to_attachment(r)?,
            caption_meta: r.get("caption_meta")?,
        },
    };
    let delivery = match r.get_ref("delivery")? {
        ValueRef::Null => None,
        _ => Some(parsed(r, "delivery", DeliveryStatus::from_db)?),
    };
    Ok(StoredEntry {
        id: r.get("id")?,
        entry: Entry {
            wire_id: r.get("wire_id")?,
            author_user_id: r.get("author_user_id")?,
            sent_at: r.get("sent_at")?,
            body,
        },
        delivery,
    })
}

fn row_to_profile(r: &Row<'_>) -> rusqlite::Result<ProfileItem> {
    Ok(ProfileItem {
        user_id: r.get(0)?,
        author_device_id: r.get(1)?,
        updated_at: r.get(2)?,
        display_name: r.get(3)?,
        bio: r.get(4)?,
    })
}
