//! What this device owes other devices, and what it owes the server itself. Each is a row written
//! in the transaction that made it owed. One for other devices names what is owed rather than
//! holding a copy; the message is built when it is sent.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, ToSql, params};

use crate::entry::EntryKind;
use crate::error::ObscuraError;
use crate::proto::client::{
    ClientMessage, FriendAccept, FriendListSync, FriendRequest, SeenReceipt,
    client_message::Payload,
};
use crate::store::{
    DbContext, PostCommitEffect, content_store, device_store, friend_store, parsed,
};
use crate::types::{ClientEvent, Friend, FriendStatus, MAX_EPHEMERAL_AGE_MS, StoredAttachment};

/// How entry `e` fares with everyone but its author, as `DeliveryStatus`; `NULL` if this device
/// sent it to nobody else.
pub const DELIVERY_STATUS: &str = "(SELECT CASE
        WHEN count(*) = 0 THEN NULL
        WHEN sum(d.state = 'waiting') > 0 THEN 'sending'
        WHEN sum(d.state = 'sent') > 0 THEN 'sent'
        ELSE 'failed'
    END FROM deliveries d WHERE d.entry_id = e.id AND d.recipient_user_id != e.author_user_id)";

/// Separate so that a long upload holds up no messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    Devices,
    Server,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwedToServer {
    PushToken(String),
    Upload { attachment_id: String },
}

/// Something true of this account now. What it says is read when it is sent, so a recipient is
/// owed each fact at most once, and never too late for it to matter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fact {
    /// Where the friendship with the recipient stands.
    Friendship,
    FriendList,
    Profile,
}

impl Fact {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Friendship => "friendship",
            Self::FriendList => "friend_list",
            Self::Profile => "profile",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        [Self::Friendship, Self::FriendList, Self::Profile]
            .into_iter()
            .find(|f| f.as_str() == value)
    }
}

/// One message to deliver, to everyone still owed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owed {
    Friendship {
        user_id: String,
    },
    FriendList,
    Profile,
    Receipt {
        author_user_id: String,
        wire_id: String,
    },
    Entry {
        id: i64,
    },
}

impl Owed {
    /// The fact this is, and its one recipient if each is told something different.
    fn fact(&self) -> Option<(Fact, Option<&str>)> {
        match self {
            Self::Friendship { user_id } => Some((Fact::Friendship, Some(user_id))),
            Self::FriendList => Some((Fact::FriendList, None)),
            Self::Profile => Some((Fact::Profile, None)),
            Self::Receipt { .. } | Self::Entry { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outgoing {
    pub message: ClientMessage,
    pub recipients: Vec<String>,
    /// The newest fact row `message` answers; a fact owed again since then stays owed.
    through_seq: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    /// Entries report this to the user. Everything refused stays owed.
    Refused,
}

pub fn owe_fact<'a>(
    ctx: &DbContext<'_>,
    fact: Fact,
    recipients: impl IntoIterator<Item = &'a String>,
) -> Result<(), ObscuraError> {
    let mut insert = ctx.conn.prepare_cached(
        "INSERT OR REPLACE INTO owed_facts (fact, recipient_user_id) VALUES (?1, ?2)",
    )?;
    for recipient in recipients {
        insert.execute(params![fact.as_str(), recipient])?;
    }
    ctx.push_effect(PostCommitEffect::DeliveryOwed(Lane::Devices));
    Ok(())
}

pub fn owe_receipt<'a>(
    ctx: &DbContext<'_>,
    author_user_id: &str,
    wire_id: &str,
    viewed_at: i64,
    recipients: impl IntoIterator<Item = &'a String>,
) -> Result<(), ObscuraError> {
    let mut insert = ctx.conn.prepare_cached(
        "INSERT OR REPLACE INTO owed_receipts (author_user_id, wire_id, recipient_user_id, viewed_at)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    for recipient in recipients {
        insert.execute(params![author_user_id, wire_id, recipient, viewed_at])?;
    }
    ctx.push_effect(PostCommitEffect::DeliveryOwed(Lane::Devices));
    Ok(())
}

pub fn owe_entry<'a>(
    ctx: &DbContext<'_>,
    entry_id: i64,
    recipients: impl IntoIterator<Item = &'a String>,
) -> Result<(), ObscuraError> {
    let mut insert = ctx.conn.prepare_cached(
        "INSERT INTO deliveries (entry_id, recipient_user_id, state) VALUES (?1, ?2, 'waiting')",
    )?;
    for recipient in recipients {
        insert.execute(params![entry_id, recipient])?;
    }
    ctx.push_effect(PostCommitEffect::DeliveryOwed(Lane::Devices));
    Ok(())
}

pub fn owe_push_token(ctx: &DbContext<'_>, token: &str) -> Result<(), ObscuraError> {
    ctx.conn.execute(
        "INSERT OR REPLACE INTO owed_push_token (id, token) VALUES (1, ?1)",
        params![token],
    )?;
    ctx.push_effect(PostCommitEffect::DeliveryOwed(Lane::Server));
    Ok(())
}

/// Stores `attachment`, which the entries that use it need first. They wait for the upload.
pub fn owe_upload(
    ctx: &DbContext<'_>,
    attachment: &StoredAttachment,
    ciphertext: &[u8],
) -> Result<(), ObscuraError> {
    content_store::insert_attachment(ctx.conn, attachment, Some(ciphertext))?;
    ctx.push_effect(PostCommitEffect::DeliveryOwed(Lane::Server));
    Ok(())
}

pub fn all_owed_to_server(
    conn: &Connection,
    now_ms: i64,
) -> Result<Vec<OwedToServer>, ObscuraError> {
    let mut owed = conn
        .prepare_cached("SELECT token FROM owed_push_token")?
        .query_map([], |r| Ok(OwedToServer::PushToken(r.get(0)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    owed.extend(
        conn.prepare_cached(
            "SELECT id FROM attachments a WHERE server_id IS NULL AND EXISTS (
                 SELECT 1 FROM entries WHERE attachment_id = a.id AND expires_at > ?1
             ) ORDER BY rowid",
        )?
        .query_map(params![now_ms], |r| {
            Ok(OwedToServer::Upload {
                attachment_id: r.get(0)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?,
    );
    Ok(owed)
}

pub fn settle_push_token(conn: &Connection, token: &str) -> Result<(), ObscuraError> {
    conn.execute(
        "DELETE FROM owed_push_token WHERE token = ?1",
        params![token],
    )?;
    Ok(())
}

pub fn settle_upload(
    ctx: &DbContext<'_>,
    attachment_id: &str,
    server_id: &str,
) -> Result<(), ObscuraError> {
    ctx.conn.execute(
        "UPDATE attachments SET server_id = ?2, ciphertext = NULL WHERE id = ?1",
        params![attachment_id, server_id],
    )?;
    ctx.push_effect(PostCommitEffect::DeliveryOwed(Lane::Devices));
    Ok(())
}

/// The upload stays owed, but until it is accepted nobody gets the entries that use it.
pub fn refuse_upload(ctx: &DbContext<'_>, attachment_id: &str) -> Result<(), ObscuraError> {
    let changed = update_states(
        ctx.conn,
        "UPDATE deliveries SET state = 'refused' WHERE state = 'waiting'
         AND entry_id IN (SELECT id FROM entries WHERE attachment_id = ?1)
         RETURNING entry_id, recipient_user_id",
        params![attachment_id],
    )?;
    announce(ctx, changed)
}

/// Everything owed to other devices now: facts first, as the rest may make no sense without them.
pub fn all_owed(conn: &Connection, now_ms: i64) -> Result<Vec<Owed>, ObscuraError> {
    let mut owed = conn
        .prepare_cached(
            "SELECT fact, recipient_user_id, min(seq) AS first FROM owed_facts
             GROUP BY fact, CASE fact WHEN 'friendship' THEN recipient_user_id END
             ORDER BY first",
        )?
        .query_map([], |r| {
            Ok(match parsed(r, "fact", Fact::parse)? {
                Fact::Friendship => Owed::Friendship { user_id: r.get(1)? },
                Fact::FriendList => Owed::FriendList,
                Fact::Profile => Owed::Profile,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    owed.extend(
        conn.prepare_cached(
            "SELECT author_user_id, wire_id FROM owed_receipts WHERE viewed_at > ?1
             GROUP BY author_user_id, wire_id ORDER BY min(viewed_at)",
        )?
        .query_map(params![now_ms - MAX_EPHEMERAL_AGE_MS], |r| {
            Ok(Owed::Receipt {
                author_user_id: r.get(0)?,
                wire_id: r.get(1)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?,
    );
    owed.extend(
        conn.prepare_cached(
            "SELECT id FROM entries WHERE expires_at > ?1 AND id IN (
                 SELECT entry_id FROM deliveries WHERE state IN ('waiting', 'refused')
             ) ORDER BY sent_at, id",
        )?
        .query_map(params![now_ms], |r| Ok(Owed::Entry { id: r.get(0)? }))?
        .collect::<Result<Vec<_>, _>>()?,
    );
    Ok(owed)
}

/// Builds the message for `owed` as things stand now; `None` if it is no longer owed, or is an
/// entry that waits for an upload.
pub fn build(
    conn: &Connection,
    owed: &Owed,
    own_username: &str,
    now_ms: i64,
) -> Result<Option<Outgoing>, ObscuraError> {
    let at_now = |payload| ClientMessage {
        timestamp: now_ms.max(0) as u64,
        payload: Some(payload),
    };
    let message = match owed {
        Owed::Friendship { user_id } => {
            match friend_store::get(conn, user_id)?.map(|f| f.status) {
                Some(FriendStatus::PendingSent) => {
                    Some(at_now(Payload::FriendRequest(FriendRequest {
                        username: own_username.to_owned(),
                    })))
                }
                Some(FriendStatus::Accepted) => {
                    Some(at_now(Payload::FriendAccept(FriendAccept {})))
                }
                Some(FriendStatus::PendingReceived) | None => None,
            }
        }
        Owed::FriendList => {
            let list = friend_store::list(conn)?;
            Some(at_now(Payload::FriendListSync(FriendListSync {
                version: list.version,
                friends: list.friends.iter().map(Friend::to_proto).collect(),
            })))
        }
        Owed::Profile => match device_store::local_user(conn)? {
            Some(own) => content_store::get_profile(conn, &own)?.map(|p| p.to_client_message()),
            None => None,
        },
        Owed::Receipt {
            author_user_id,
            wire_id,
        } => conn
            .query_row(
                "SELECT max(viewed_at) FROM owed_receipts WHERE author_user_id = ?1 AND wire_id = ?2",
                params![author_user_id, wire_id],
                |r| r.get::<_, Option<i64>>(0),
            )?
            .map(|viewed_at| {
                at_now(Payload::SeenReceipt(SeenReceipt {
                    entry_id: wire_id.clone(),
                    peer_user_id: author_user_id.clone(),
                    viewed_at: viewed_at.max(0) as u64,
                }))
            }),
        Owed::Entry { id } => {
            content_store::get_entry(conn, *id, now_ms)?.and_then(|e| e.entry.to_client_message())
        }
    };
    let Some(message) = message else {
        return Ok(None);
    };
    let (recipients, through_seq) = recipients(conn, owed)?;
    Ok((!recipients.is_empty()).then_some(Outgoing {
        message,
        recipients,
        through_seq,
    }))
}

fn recipients(conn: &Connection, owed: &Owed) -> Result<(Vec<String>, i64), ObscuraError> {
    let names = |sql: &str, args: &[&dyn ToSql]| {
        conn.prepare_cached(sql)?
            .query_map(args, |r| r.get(0))?
            .collect::<Result<Vec<String>, _>>()
    };
    if let Some((fact, only)) = owed.fact() {
        let user_ids = names(
            "SELECT recipient_user_id FROM owed_facts
             WHERE fact = ?1 AND recipient_user_id = ifnull(?2, recipient_user_id)",
            &[&fact.as_str(), &only],
        )?;
        let through_seq = conn.query_row(
            "SELECT ifnull(max(seq), 0) FROM owed_facts WHERE fact = ?1",
            params![fact.as_str()],
            |r| r.get(0),
        )?;
        return Ok((user_ids, through_seq));
    }
    let user_ids = match owed {
        Owed::Receipt {
            author_user_id,
            wire_id,
        } => names(
            "SELECT recipient_user_id FROM owed_receipts
             WHERE author_user_id = ?1 AND wire_id = ?2",
            &[author_user_id, wire_id],
        )?,
        Owed::Entry { id } => names(
            "SELECT recipient_user_id FROM deliveries
             WHERE entry_id = ?1 AND state IN ('waiting', 'refused')",
            &[id],
        )?,
        _ => Vec::new(),
    };
    Ok((user_ids, 0))
}

/// Records what became of `owed` for some of its recipients.
pub fn settle(
    ctx: &DbContext<'_>,
    owed: &Owed,
    outgoing: &Outgoing,
    recipients: &[String],
    outcome: Outcome,
) -> Result<(), ObscuraError> {
    if let Owed::Entry { id } = owed {
        let mut changed = Vec::new();
        for recipient in recipients {
            changed.extend(match outcome {
                // Whether or not it was cancelled meanwhile, it arrived.
                Outcome::Sent => update_states(
                    ctx.conn,
                    "UPDATE deliveries SET state = 'sent'
                     WHERE entry_id = ?1 AND recipient_user_id = ?2 RETURNING entry_id, recipient_user_id",
                    params![id, recipient],
                )?,
                Outcome::Refused => update_states(
                    ctx.conn,
                    "UPDATE deliveries SET state = 'refused'
                     WHERE entry_id = ?1 AND recipient_user_id = ?2 AND state = 'waiting'
                     RETURNING entry_id, recipient_user_id",
                    params![id, recipient],
                )?,
            });
        }
        return announce(ctx, changed);
    }
    if outcome == Outcome::Refused {
        return Ok(());
    }
    for recipient in recipients {
        if let Some((fact, _)) = owed.fact() {
            ctx.conn.execute(
                "DELETE FROM owed_facts WHERE fact = ?1 AND recipient_user_id = ?2 AND seq <= ?3",
                params![fact.as_str(), recipient, outgoing.through_seq],
            )?;
        } else if let Owed::Receipt {
            author_user_id,
            wire_id,
        } = owed
        {
            ctx.conn.execute(
                "DELETE FROM owed_receipts
                 WHERE author_user_id = ?1 AND wire_id = ?2 AND recipient_user_id = ?3",
                params![author_user_id, wire_id, recipient],
            )?;
        }
    }
    Ok(())
}

/// Stops owing `user_id` anything. Entries keep a record that they never arrived.
pub fn cancel_recipient(ctx: &DbContext<'_>, user_id: &str) -> Result<(), ObscuraError> {
    for table in ["owed_facts", "owed_receipts"] {
        ctx.conn.execute(
            &format!("DELETE FROM {table} WHERE recipient_user_id = ?1"),
            params![user_id],
        )?;
    }
    let changed = update_states(
        ctx.conn,
        "UPDATE deliveries SET state = 'cancelled'
         WHERE recipient_user_id = ?1 AND state IN ('waiting', 'refused') RETURNING entry_id, recipient_user_id",
        params![user_id],
    )?;
    announce(ctx, changed)
}

pub fn remove_expired_receipts(conn: &Connection, now_ms: i64) -> Result<usize, ObscuraError> {
    Ok(conn.execute(
        "DELETE FROM owed_receipts WHERE viewed_at <= ?1",
        params![now_ms - MAX_EPHEMERAL_AGE_MS],
    )?)
}

fn update_states(
    conn: &Connection,
    sql: &str,
    args: impl rusqlite::Params,
) -> Result<Vec<(i64, String)>, ObscuraError> {
    Ok(conn
        .prepare_cached(sql)?
        .query_map(args, |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?)
}

/// Reports entries whose status changed. An own device's row never changes it, and neither does
/// anybody's while somebody else is still waiting.
fn announce(ctx: &DbContext<'_>, changed: Vec<(i64, String)>) -> Result<(), ObscuraError> {
    let mut settled_kind = ctx.conn.prepare_cached(&format!(
        "SELECT kind FROM entries e WHERE id = ?1 AND author_user_id != ?2
         AND {DELIVERY_STATUS} != 'sending'"
    ))?;
    let mut kinds = BTreeMap::new();
    for (id, recipient) in changed {
        let kind = settled_kind
            .query_row(params![id, recipient], |r| {
                parsed(r, "kind", EntryKind::parse)
            })
            .optional()?;
        kinds.extend(kind.map(|kind| (id, kind)));
    }
    for kind in kinds.into_values() {
        ctx.push_event(ClientEvent::DeliveryChanged {
            kind: kind.content_kind(),
        });
    }
    Ok(())
}
