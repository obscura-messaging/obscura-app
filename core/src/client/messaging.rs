use rusqlite::Connection;
use uuid::Uuid;

use crate::crypto::attachment;
use crate::entry::{Entry, EntryBody, non_empty};
use crate::error::ObscuraError;
use crate::expiry;
use crate::media;
use crate::proto::client::{ClientMessage, TypingSignal, client_message::Payload};
use crate::store::outbox::{self, Fact};
use crate::store::{DbContext, content_store, friend_store};
use crate::types::{
    ConversationItem, MediaType, ProfileItem, StoredAttachment, StoryItem, TypingState,
};
use crate::wire::typing::typing_conv_id;

use super::{ObscuraClient, generate_wire_id};

#[uniffi::export(async_runtime = "tokio")]
impl ObscuraClient {
    pub async fn get_conversation_items(&self) -> Result<Vec<ConversationItem>, ObscuraError> {
        let now = (self.clock)();
        self.db
            .read(move |conn| content_store::get_conversation_items(conn, now))
            .await
    }

    pub async fn send_message(
        &self,
        peer_user_id: String,
        content: String,
    ) -> Result<i64, ObscuraError> {
        let own_user_id = self.auth.require_credentials()?.user_id;
        let sent_at = (self.clock)();
        let entry = Entry {
            wire_id: generate_wire_id("dm", sent_at),
            author_user_id: own_user_id,
            sent_at,
            body: EntryBody::Message {
                peer_user_id,
                viewed_at: None,
                text: content,
            },
        };
        self.db.write_tx(move |ctx| add_entry(ctx, &entry)).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn send_capture(
        &self,
        file_path: String,
        media_type: MediaType,
        caption: String,
        caption_meta: Option<String>,
        display_duration: i32,
        peer_user_ids: Vec<String>,
        to_story: bool,
    ) -> Result<(), ObscuraError> {
        let own_user_id = self.auth.require_credentials()?.user_id;
        let encrypted = attachment::encrypt(&read_capture(&file_path, media_type)?)?;
        let attachment = StoredAttachment {
            id: Uuid::new_v4().to_string(),
            server_id: None,
            content_key: encrypted.content_key.to_vec(),
            nonce: encrypted.nonce.to_vec(),
            media_type,
        };

        let sent_at = (self.clock)();
        let caption_meta = caption_meta.and_then(non_empty);
        let mut entries: Vec<Entry> = peer_user_ids
            .into_iter()
            .map(|peer_user_id| Entry {
                wire_id: generate_wire_id("pix", sent_at),
                author_user_id: own_user_id.clone(),
                sent_at,
                body: EntryBody::Pix {
                    peer_user_id,
                    viewed_at: None,
                    attachment: attachment.clone(),
                    caption: non_empty(caption.clone()),
                    caption_meta: caption_meta.clone(),
                    display_duration,
                },
            })
            .collect();
        if to_story {
            entries.push(Entry {
                wire_id: generate_wire_id("story", sent_at),
                author_user_id: own_user_id,
                sent_at,
                body: EntryBody::Story {
                    content: caption,
                    attachment: Some(attachment.clone()),
                    caption_meta,
                },
            });
        }
        self.db
            .write_tx(move |ctx| {
                outbox::owe_upload(ctx, &attachment, &encrypted.ciphertext)?;
                entries
                    .iter()
                    .try_for_each(|entry| add_entry(ctx, entry).map(drop))
            })
            .await
    }

    pub async fn mark_seen(&self, entry_id: i64) -> Result<(), ObscuraError> {
        let own_user_id = self.auth.require_credentials()?.user_id;
        let now = (self.clock)();
        self.db
            .write_tx(move |ctx| {
                let Some((author_user_id, wire_id)) =
                    content_store::mark_seen(ctx.conn, entry_id, &own_user_id, now)?
                else {
                    return Ok(());
                };
                let mut recipients = vec![&own_user_id];
                if friend_store::is_accepted(ctx.conn, &author_user_id)? {
                    recipients.push(&author_user_id);
                }
                outbox::owe_receipt(ctx, &author_user_id, &wire_id, now, recipients)
            })
            .await
    }

    pub async fn get_stories(&self) -> Result<Vec<StoryItem>, ObscuraError> {
        let now = (self.clock)();
        self.db
            .read(move |conn| content_store::get_stories(conn, now))
            .await
    }

    pub async fn get_profiles(&self) -> Result<Vec<ProfileItem>, ObscuraError> {
        self.db.read(content_store::get_profiles).await
    }

    pub async fn update_profile(
        &self,
        display_name: String,
        bio: String,
    ) -> Result<(), ObscuraError> {
        let own = self.auth.require_credentials()?;
        let now = (self.clock)();
        self.db
            .write_tx(move |ctx| {
                let existing = content_store::get_profile(ctx.conn, &own.user_id)?;
                let item = ProfileItem {
                    user_id: own.user_id,
                    author_device_id: own.device_id,
                    updated_at: now.max(existing.map_or(1, |e| e.updated_at + 1)),
                    display_name,
                    bio,
                };
                content_store::insert_profile(ctx.conn, &item)?;
                outbox::owe_fact(ctx, Fact::Profile, &friends_and(ctx.conn, &item.user_id)?)
            })
            .await
    }

    pub async fn send_typing(
        &self,
        peer_user_id: String,
        state: TypingState,
    ) -> Result<(), ObscuraError> {
        if peer_user_id.trim().is_empty() {
            return Err(ObscuraError::invalid_arg("peerUserId must not be blank"));
        }
        let self_creds = self.auth.require_credentials()?;
        let context_id = typing_conv_id(&self_creds.user_id, &peer_user_id);
        self.send_typing_in_context(&[peer_user_id], &context_id, state)
            .await
    }

    pub fn observe_peer_typing(&self, peer_user_id: String) -> Result<(), ObscuraError> {
        if peer_user_id.trim().is_empty() {
            return Err(ObscuraError::invalid_arg("peerUserId must not be blank"));
        }
        let self_creds = self.auth.require_credentials()?;
        let context_id = typing_conv_id(&self_creds.user_id, &peer_user_id);
        self.typing.observe_peer(&peer_user_id, &context_id);
        Ok(())
    }

    pub fn stop_observing_peer_typing(&self, peer_user_id: String) {
        self.typing.stop_observing_peer(&peer_user_id);
    }
}

impl ObscuraClient {
    pub async fn sweep_expired(&self) {
        if let Err(e) = self.sweep_expired_at((self.clock)()).await {
            self.log(format!("SWEEP failed: {e}"));
        }
    }

    pub async fn sweep_expired_at(&self, now: i64) -> Result<(), ObscuraError> {
        expiry::sweep(&self.db, self.attachment_cache_dir.as_deref(), now, |m| {
            self.log(m)
        })
        .await
    }

    pub async fn send_typing_in_context(
        &self,
        recipient_user_ids: &[String],
        context_id: &str,
        state: TypingState,
    ) -> Result<(), ObscuraError> {
        if context_id.trim().is_empty() {
            return Err(ObscuraError::invalid_arg("contextId must not be blank"));
        }
        self.auth.require_credentials()?;
        if !self.typing.should_send(context_id, state, (self.clock)()) {
            return Ok(());
        }
        self.auth.require_fresh_token().await?;
        let msg = ClientMessage {
            timestamp: (self.clock)().max(0) as u64,
            payload: Some(Payload::TypingSignal(TypingSignal {
                context_id: context_id.to_owned(),
                state: state.to_proto(),
            })),
        };
        for (_, res) in self.sender.send(recipient_user_ids, &msg, true).await {
            if let Err(e) = res {
                self.log(format!("TYPING not delivered to a recipient: {e}"));
            }
        }
        Ok(())
    }
}

fn read_capture(file_path: &str, media_type: MediaType) -> Result<Vec<u8>, ObscuraError> {
    let file = std::fs::read(file_path)
        .map_err(|e| ObscuraError::storage(format!("Failed to read capture file: {e}")))?;
    match media_type {
        MediaType::Photo => media::strip_jpeg_metadata(&file),
        // mp4/mov metadata atoms (creation time, location) are not stripped yet.
        MediaType::Video => Ok(file),
    }
}

fn require_recipient(
    conn: &Connection,
    peer_user_id: &str,
    own_user_id: &str,
) -> Result<(), ObscuraError> {
    if peer_user_id == own_user_id {
        return Err(ObscuraError::invalid_arg("Cannot message yourself"));
    }
    if !friend_store::is_accepted(conn, peer_user_id)? {
        return Err(ObscuraError::invalid_arg("Not a friend"));
    }
    Ok(())
}

fn friends_and(conn: &Connection, own_user_id: &str) -> Result<Vec<String>, ObscuraError> {
    let mut recipients = friend_store::accepted_ids(conn)?;
    recipients.push(own_user_id.to_owned());
    Ok(recipients)
}

/// Stores an own entry and owes it to everyone it is for, own devices included.
fn add_entry(ctx: &DbContext<'_>, entry: &Entry) -> Result<i64, ObscuraError> {
    let own_user_id = &entry.author_user_id;
    let recipients = match &entry.body {
        EntryBody::Message { peer_user_id, .. } | EntryBody::Pix { peer_user_id, .. } => {
            require_recipient(ctx.conn, peer_user_id, own_user_id)?;
            vec![peer_user_id.clone(), own_user_id.clone()]
        }
        EntryBody::Story { .. } => friends_and(ctx.conn, own_user_id)?,
    };
    let id = content_store::insert_entry(ctx.conn, entry)?
        .ok_or_else(|| ObscuraError::storage("Entry id already in use"))?;
    outbox::owe_entry(ctx, id, &recipients)?;
    Ok(id)
}
