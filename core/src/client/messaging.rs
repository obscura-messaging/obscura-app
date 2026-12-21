use crate::crypto::attachment;
use crate::error::ObscuraError;
use crate::proto::client::{ClientMessage, SeenReceipt, TypingSignal, client_message::Payload};
use crate::store::content_store;
use crate::types::{
    CaptureResult, ConversationItem, EntryModel, MediaType, ProfileItem, StoredAttachment,
    StoryItem, SubmissionStatus, TypingState,
};

use super::{ObscuraClient, dedup_peers, generate_entry_id, send_failed};

impl ObscuraClient {
    pub(super) async fn send_message_impl(
        &self,
        peer_user_id: String,
        content: String,
    ) -> Result<String, ObscuraError> {
        if peer_user_id.trim().is_empty() {
            return Err(ObscuraError::invalid_arg("peerUserId must not be blank"));
        }
        let self_creds = self.require_fresh_token().await?;
        if peer_user_id == self_creds.user_id {
            return Err(ObscuraError::invalid_arg("Cannot message yourself"));
        }
        let sent_at = (self.clock)();
        let id = generate_entry_id("dm", sent_at);
        let item = ConversationItem::message(
            id.clone(),
            peer_user_id.clone(),
            self_creds.user_id.clone(),
            sent_at,
            content,
            None,
        );
        let item_for_db = item.clone();
        self.db
            .write_tx(move |ctx| content_store::insert_conversation(ctx.conn, &item_for_db, None))
            .await?;

        let accepted = self.accepted_friend_ids(&self_creds.user_id).await?;
        let peers: Vec<String> = if accepted.contains(&peer_user_id) {
            vec![peer_user_id.clone()]
        } else {
            Vec::new()
        };
        let report = self
            .send_to_peers_and_self(&self_creds.user_id, &peers, &item.to_client_message(None))
            .await;
        if peers.is_empty() || !report.any_accepted() {
            let id_clone = id.clone();
            self.db
                .write_tx(move |ctx| {
                    content_store::set_conversation_undelivered(ctx.conn, &id_clone, true)
                })
                .await?;
            return Err(send_failed(EntryModel::DirectMessage, &report));
        }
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
    ) -> Result<CaptureResult, ObscuraError> {
        let self_creds = self.require_fresh_token().await?;
        for peer in &peer_user_ids {
            if peer.trim().is_empty() {
                return Err(ObscuraError::invalid_arg("peerUserId must not be blank"));
            }
            if peer == &self_creds.user_id {
                return Err(ObscuraError::invalid_arg("Cannot message yourself"));
            }
        }
        let attachment = self
            .upload_attachment_path(&file_path, media_type)
            .await?
            .into_stored(media_type);
        let mut undelivered_peers = Vec::new();
        for peer in &peer_user_ids {
            if let Err(e) = self
                .send_pix(
                    peer,
                    attachment.clone(),
                    &caption,
                    caption_meta.as_deref(),
                    display_duration,
                )
                .await
            {
                self.log(format!("send.pix failed: {e}"));
                undelivered_peers.push(peer.clone());
            }
        }
        let mut story_undelivered = false;
        if to_story
            && let Err(e) = self
                .post_story(caption, Some(attachment), caption_meta)
                .await
        {
            self.log(format!("send.story failed: {e}"));
            story_undelivered = true;
        }
        Ok(CaptureResult {
            undelivered_peer_user_ids: undelivered_peers,
            story_undelivered,
        })
    }

    pub(super) async fn mark_seen_impl(&self, entry_id: String) -> Result<(), ObscuraError> {
        if entry_id.trim().is_empty() {
            return Err(ObscuraError::invalid_arg("entryId must not be blank"));
        }
        let self_creds = self.require_fresh_token().await?;
        let eid = entry_id.clone();
        let Some(row) = self
            .db
            .read(move |conn| content_store::get_conversation(conn, &eid))
            .await?
        else {
            return Ok(());
        };
        if row.author_user_id == self_creds.user_id || row.viewed_at.is_some() {
            return Ok(());
        }
        let now = (self.clock)();
        let eid = entry_id.clone();
        self.db
            .write_tx(move |ctx| content_store::mark_conversation_viewed(ctx.conn, &eid, now))
            .await?;

        let msg = ClientMessage {
            timestamp: now.max(0) as u64,
            payload: Some(Payload::SeenReceipt(SeenReceipt {
                entry_id,
                peer_user_id: row.peer_user_id.clone(),
                viewed_at: now.max(0) as u64,
            })),
        };
        let accepted = self.accepted_friend_ids(&self_creds.user_id).await?;
        let peers: Vec<String> = if accepted.contains(&row.peer_user_id) {
            vec![row.peer_user_id]
        } else {
            Vec::new()
        };
        self.send_to_peers_and_self(&self_creds.user_id, &peers, &msg)
            .await;
        Ok(())
    }

    pub(super) async fn update_profile_impl(
        &self,
        display_name: String,
        bio: String,
    ) -> Result<(), ObscuraError> {
        let self_creds = self.require_fresh_token().await?;
        let uid = self_creds.user_id.clone();
        let existing = self
            .db
            .read(move |conn| content_store::get_profile(conn, &uid))
            .await?;
        let now = (self.clock)();
        let updated_at = now.max(existing.map(|e| e.updated_at + 1).unwrap_or(1));
        let item = ProfileItem {
            user_id: self_creds.user_id.clone(),
            author_device_id: self_creds.device_id.clone(),
            updated_at,
            display_name,
            bio,
        };
        let item_for_db = item.clone();
        self.db
            .write_tx(move |ctx| content_store::insert_profile(ctx.conn, &item_for_db))
            .await?;

        let peers: Vec<String> = self
            .accepted_friend_ids(&self_creds.user_id)
            .await?
            .into_iter()
            .collect();
        let report = self
            .send_to_peers_and_self(&self_creds.user_id, &peers, &item.to_client_message())
            .await;
        if !peers.is_empty() && !report.any_accepted() {
            let uid = self_creds.user_id;
            self.db
                .write_tx(move |ctx| {
                    content_store::set_profile_undelivered(ctx.conn, &uid, updated_at, true)
                })
                .await?;
            return Err(send_failed(EntryModel::Profile, &report));
        }
        Ok(())
    }

    pub(super) async fn flush_outbox_impl(&self) -> Result<i32, ObscuraError> {
        let self_creds = self.require_fresh_token().await?;
        let accepted = self.accepted_friend_ids(&self_creds.user_id).await?;
        let all_accepted: Vec<String> = accepted.iter().cloned().collect();
        let mut delivered = 0i32;

        let undelivered_msgs = self
            .db
            .read(content_store::get_undelivered_messages)
            .await?;
        for (row, att) in undelivered_msgs {
            if !accepted.contains(&row.peer_user_id) {
                continue;
            }
            let peers = vec![row.peer_user_id.clone()];
            let report = self
                .send_to_peers_and_self(
                    &self_creds.user_id,
                    &peers,
                    &row.to_client_message(att.as_ref()),
                )
                .await;
            if report.any_accepted() {
                let row_id = row.id;
                self.db
                    .write_tx(move |ctx| {
                        content_store::set_conversation_undelivered(ctx.conn, &row_id, false)
                    })
                    .await?;
                delivered += 1;
            }
        }

        let undelivered_stories = self.db.read(content_store::get_undelivered_stories).await?;
        for (row, att) in undelivered_stories {
            let report = self
                .send_to_peers_and_self(
                    &self_creds.user_id,
                    &all_accepted,
                    &row.to_client_message(att.as_ref()),
                )
                .await;
            if all_accepted.is_empty() || report.any_accepted() {
                let row_id = row.id;
                self.db
                    .write_tx(move |ctx| {
                        content_store::set_story_undelivered(ctx.conn, &row_id, false)
                    })
                    .await?;
                delivered += 1;
            }
        }

        let undelivered_profiles = self
            .db
            .read(content_store::get_undelivered_profiles)
            .await?;
        for row in undelivered_profiles {
            let report = self
                .send_to_peers_and_self(
                    &self_creds.user_id,
                    &all_accepted,
                    &row.to_client_message(),
                )
                .await;
            if all_accepted.is_empty() || report.any_accepted() {
                let uid = row.user_id;
                let updated_at = row.updated_at;
                self.db
                    .write_tx(move |ctx| {
                        content_store::set_profile_undelivered(ctx.conn, &uid, updated_at, false)
                    })
                    .await?;
                delivered += 1;
            }
        }

        Ok(delivered)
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

    pub async fn post_story(
        &self,
        content: String,
        attachment: Option<StoredAttachment>,
        caption_meta: Option<String>,
    ) -> Result<String, ObscuraError> {
        let self_creds = self.require_fresh_token().await?;
        let sent_at = (self.clock)();
        let id = generate_entry_id("story", sent_at);
        let item = StoryItem::new(
            id.clone(),
            self_creds.user_id.clone(),
            sent_at,
            content,
            attachment.as_ref().map(StoredAttachment::as_ref),
            caption_meta.filter(|s| !s.is_empty()),
        );
        let item_for_db = item.clone();
        let att_for_db = attachment.clone();
        self.db
            .write_tx(move |ctx| {
                content_store::insert_story(ctx.conn, &item_for_db, att_for_db.as_ref())
            })
            .await?;

        let peers: Vec<String> = self
            .accepted_friend_ids(&self_creds.user_id)
            .await?
            .into_iter()
            .collect();
        let report = self
            .send_to_peers_and_self(
                &self_creds.user_id,
                &peers,
                &item.to_client_message(attachment.as_ref()),
            )
            .await;
        if !peers.is_empty() && !report.any_accepted() {
            let id_clone = id.clone();
            self.db
                .write_tx(move |ctx| {
                    content_store::set_story_undelivered(ctx.conn, &id_clone, true)
                })
                .await?;
            return Err(send_failed(EntryModel::Story, &report));
        }
        Ok(id)
    }

    pub async fn send_pix(
        &self,
        peer_user_id: &str,
        attachment: StoredAttachment,
        caption: &str,
        caption_meta: Option<&str>,
        display_duration: i32,
    ) -> Result<String, ObscuraError> {
        if peer_user_id.trim().is_empty() {
            return Err(ObscuraError::invalid_arg("peerUserId must not be blank"));
        }
        let self_creds = self.require_fresh_token().await?;
        if peer_user_id == self_creds.user_id {
            return Err(ObscuraError::invalid_arg("Cannot message yourself"));
        }
        let sent_at = (self.clock)();
        let id = generate_entry_id("pix", sent_at);
        let item = ConversationItem::pix(
            id.clone(),
            peer_user_id.to_owned(),
            self_creds.user_id.clone(),
            sent_at,
            attachment.as_ref(),
            (!caption.is_empty()).then(|| caption.to_owned()),
            caption_meta.filter(|s| !s.is_empty()).map(str::to_owned),
            display_duration,
            None,
        );
        let item_for_db = item.clone();
        let att_for_db = attachment.clone();
        self.db
            .write_tx(move |ctx| {
                content_store::insert_conversation(ctx.conn, &item_for_db, Some(&att_for_db))
            })
            .await?;

        let accepted = self.accepted_friend_ids(&self_creds.user_id).await?;
        let peers: Vec<String> = if accepted.contains(peer_user_id) {
            vec![peer_user_id.to_owned()]
        } else {
            Vec::new()
        };
        let report = self
            .send_to_peers_and_self(
                &self_creds.user_id,
                &peers,
                &item.to_client_message(Some(&attachment)),
            )
            .await;
        if peers.is_empty() || !report.any_accepted() {
            let id_clone = id.clone();
            self.db
                .write_tx(move |ctx| {
                    content_store::set_conversation_undelivered(ctx.conn, &id_clone, true)
                })
                .await?;
            return Err(send_failed(EntryModel::Pix, &report));
        }
        Ok(id)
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
        let self_creds = self.auth.require_credentials()?;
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
        let peers = dedup_peers(recipient_user_ids, &self_creds.user_id);
        let results = self.sender.send(&peers, &msg).await;
        for recipient in &peers {
            let rec_results: Vec<_> = results.iter().filter(|r| &r.user_id == recipient).collect();
            if !rec_results
                .iter()
                .any(|r| r.status == SubmissionStatus::Accepted)
            {
                let reasons = rec_results
                    .iter()
                    .map(|r| r.failure_reason())
                    .collect::<Vec<_>>()
                    .join(", ");
                self.log(format!("TYPING not delivered to a recipient: {reasons}"));
            }
        }
        Ok(())
    }
}
