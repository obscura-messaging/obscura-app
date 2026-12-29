use rusqlite::Connection;

use crate::crypto::attachment;
use crate::error::ObscuraError;
use crate::proto::client::{ClientMessage, SeenReceipt, TypingSignal, client_message::Payload};
use crate::store::{DbContext, content_store, friend_store, outbox};
use crate::types::{
    ConversationItem, EntryModel, MAX_EPHEMERAL_AGE_MS, MediaType, ProfileItem, StoredAttachment,
    StoryItem, TypingState,
};

use super::{ObscuraClient, generate_entry_id};

impl ObscuraClient {
    pub(super) async fn send_message_impl(
        &self,
        peer_user_id: String,
        content: String,
    ) -> Result<String, ObscuraError> {
        let own_user_id = self.auth.require_credentials()?.user_id;
        let sent_at = (self.clock)();
        let id = generate_entry_id("dm", sent_at);
        let item = ConversationItem::message(
            id.clone(),
            peer_user_id,
            own_user_id,
            sent_at,
            content,
            None,
        );
        self.db
            .write_tx(move |ctx| {
                require_recipient(ctx.conn, &item.peer_user_id, &item.author_user_id)?;
                add_conversation(ctx, &item, None)
            })
            .await?;
        Ok(id)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn send_capture_impl(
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
        let session = self.auth.generation();
        let (peers, own) = (peer_user_ids.clone(), own_user_id.clone());
        self.db
            .read(move |conn| {
                peers
                    .iter()
                    .try_for_each(|peer| require_recipient(conn, peer, &own))
            })
            .await?;
        let attachment = self
            .upload_attachment_path(&file_path, media_type)
            .await?
            .into_stored(media_type);
        if self.auth.generation() != session {
            return Err(ObscuraError::NotAuthenticated);
        }

        let sent_at = (self.clock)();
        let caption_meta = caption_meta.filter(|s| !s.is_empty());
        let pixes: Vec<ConversationItem> = peer_user_ids
            .into_iter()
            .map(|peer| {
                ConversationItem::pix(
                    generate_entry_id("pix", sent_at),
                    peer,
                    own_user_id.clone(),
                    sent_at,
                    attachment.as_ref(),
                    (!caption.is_empty()).then(|| caption.clone()),
                    caption_meta.clone(),
                    display_duration,
                    None,
                )
            })
            .collect();
        let story = to_story.then(|| {
            StoryItem::new(
                generate_entry_id("story", sent_at),
                own_user_id,
                sent_at,
                caption,
                Some(attachment.as_ref()),
                caption_meta,
            )
        });
        self.db
            .write_tx(move |ctx| {
                for pix in &pixes {
                    require_recipient(ctx.conn, &pix.peer_user_id, &pix.author_user_id)?;
                    add_conversation(ctx, pix, Some(&attachment))?;
                }
                match &story {
                    Some(story) => add_story(ctx, story, Some(&attachment)),
                    None => Ok(()),
                }
            })
            .await
    }

    pub(super) async fn mark_seen_impl(&self, entry_id: String) -> Result<(), ObscuraError> {
        if entry_id.trim().is_empty() {
            return Err(ObscuraError::invalid_arg("entryId must not be blank"));
        }
        let own_user_id = self.auth.require_credentials()?.user_id;
        let now = (self.clock)();
        self.db
            .write_tx(move |ctx| {
                let Some(row) = content_store::get_conversation(ctx.conn, &entry_id)? else {
                    return Ok(());
                };
                if row.author_user_id == own_user_id || row.viewed_at.is_some() {
                    return Ok(());
                }
                content_store::mark_conversation_viewed(ctx.conn, &entry_id, now)?;
                let mut recipients = vec![own_user_id];
                if friend_store::is_accepted(ctx.conn, &row.peer_user_id)? {
                    recipients.push(row.peer_user_id.clone());
                }
                let receipt = ClientMessage {
                    timestamp: now.max(0) as u64,
                    payload: Some(Payload::SeenReceipt(SeenReceipt {
                        entry_id,
                        peer_user_id: row.peer_user_id,
                        viewed_at: now.max(0) as u64,
                    })),
                };
                outbox::enqueue(ctx, &recipients, &receipt, now + MAX_EPHEMERAL_AGE_MS)
            })
            .await
    }

    pub(super) async fn update_profile_impl(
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
                outbox::enqueue(
                    ctx,
                    &friends_and(ctx.conn, &item.user_id)?,
                    &item.to_client_message(),
                    now + MAX_EPHEMERAL_AGE_MS,
                )
            })
            .await
    }

    pub async fn sweep_expired_at(&self, now: i64) -> Result<Vec<EntryModel>, ObscuraError> {
        let outcome = self
            .db
            .write_tx(move |ctx| content_store::sweep_expired_in_tx(ctx.conn, now))
            .await?;
        if outcome.should_checkpoint {
            self.db.truncate_wal().await?;
        }
        for media_ref in &outcome.purged_media_refs {
            if let Some(ref dir) = self.attachment_cache_dir
                && let Err(e) = attachment::purge_cached(dir, media_ref)
            {
                self.log(format!(
                    "SWEEP failed to purge cached attachment {media_ref}: {e}"
                ));
                continue;
            }
            let mref = media_ref.clone();
            self.db
                .write_tx(move |ctx| content_store::remove_pending_media_purge(ctx.conn, &mref))
                .await?;
        }
        Ok(outcome.touched_models)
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
        self.require_fresh_token().await?;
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

fn add_conversation(
    ctx: &DbContext<'_>,
    item: &ConversationItem,
    attachment: Option<&StoredAttachment>,
) -> Result<(), ObscuraError> {
    content_store::insert_conversation(ctx.conn, item, attachment)?;
    outbox::enqueue(
        ctx,
        [&item.peer_user_id, &item.author_user_id],
        &item.to_client_message(attachment),
        item.expires_at(),
    )
}

fn add_story(
    ctx: &DbContext<'_>,
    item: &StoryItem,
    attachment: Option<&StoredAttachment>,
) -> Result<(), ObscuraError> {
    content_store::insert_story(ctx.conn, item, attachment)?;
    outbox::enqueue(
        ctx,
        &friends_and(ctx.conn, &item.author_user_id)?,
        &item.to_client_message(attachment),
        item.expires_at(),
    )
}
