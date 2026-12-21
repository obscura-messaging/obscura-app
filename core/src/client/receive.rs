use std::sync::atomic::Ordering;

use prost::Message as _;

use crate::crypto::prekeys;
use crate::error::ObscuraError;
use crate::messaging::messenger::DecryptCommitError;
use crate::proto::client::{
    self, ClientMessage, EncryptedMessage, client_message::Payload, encrypted_message,
};
use crate::proto::server::Envelope;
use crate::store::content_store::{self, FriendReplyAction, PendingFriendReply};
use crate::store::device_store::{self, LocalDevice};
use crate::store::friend_store::{self, FriendList};
use crate::store::{DbContext, PostCommitEffect};
use crate::types::{
    ConversationItem, EntryModel, Friend, FriendStatus, ProfileItem, StoredAttachment, StoryItem,
    TypingState, clamp_future_timestamp, display_duration_from_wire,
};
use crate::wire::codec::{self, PayloadDisposition, payload_disposition};
use crate::wire::uuid_codec::uuid_string;

use super::ObscuraClient;

enum ReceiveFollowUp {
    None,
    Typing {
        context_id: String,
        state: Option<TypingState>,
    },
    SyncFriendList,
    FriendReply(PendingFriendReply),
}

impl ObscuraClient {
    pub async fn receive_envelope(&self, envelope: Envelope) {
        self.receive_envelope_with_ack(envelope, |id| self.gateway.ack(id))
            .await;
    }

    pub async fn receive_envelope_with_ack<F>(&self, envelope: Envelope, ack: F)
    where
        F: FnOnce(Vec<u8>) -> Result<(), ObscuraError>,
    {
        let _task_guard = self.session_task_mutex.lock().await;
        let session_gen = self.auth.generation();
        let Some(envelope_id) = uuid_string(&envelope.id) else {
            self.log(
                "RECV malformed envelope (id, sender or sender device is not 16 bytes); not acked",
            );
            return;
        };
        let Some(sender_user_id) = uuid_string(&envelope.sender_user_id) else {
            self.log(
                "RECV malformed envelope (id, sender or sender device is not 16 bytes); not acked",
            );
            return;
        };
        let Some(sender_device_id) = uuid_string(&envelope.sender_device_id) else {
            self.log(
                "RECV malformed envelope (id, sender or sender device is not 16 bytes); not acked",
            );
            return;
        };

        let env_id_check = envelope_id.clone();
        let pre_check: Result<(bool, Option<PendingFriendReply>), ObscuraError> = self
            .db
            .read(move |conn| {
                Ok((
                    content_store::contains_envelope(conn, &env_id_check)?,
                    content_store::get_pending_friend_reply(conn, &env_id_check)?,
                ))
            })
            .await;

        let pending_reply = match pre_check {
            Ok((true, _)) => {
                self.acknowledge(envelope.id, ack);
                return;
            }
            Ok((false, pending)) => pending,
            Err(e) => {
                self.log(format!("RECV duplicate lookup failed: {e}"));
                self.logger.database_error(
                    "content".to_owned(),
                    "containsEnvelope".to_owned(),
                    e.to_string(),
                );
                return;
            }
        };

        if let Some(reply) = pending_reply {
            if let Err(e) = self.execute_pending_friend_reply(&reply).await {
                self.log(format!("RECV FRIEND_REQUEST not stored: {e}"));
                self.logger.database_error(
                    "receive".to_owned(),
                    "FRIEND_REQUEST".to_owned(),
                    e.to_string(),
                );
                return;
            }
            self.acknowledge(envelope.id, ack);
            return;
        }

        let encrypted = match EncryptedMessage::decode(&envelope.message[..]) {
            Ok(enc) => enc,
            Err(e) => {
                self.log(format!("RECV decrypt failed: {e}"));
                self.logger.decrypt_failed(e.to_string());
                return;
            }
        };
        let is_prekey_msg = encrypted.r#type == encrypted_message::Type::PrekeyMessage as i32;

        let sender_uid_for_tx = sender_user_id.clone();
        let sender_dev_for_tx = sender_device_id.clone();
        let env_id_for_tx = envelope_id.clone();
        let self_uid = self.auth.credentials().map(|c| c.user_id);
        let now_ms = (self.clock)();

        let decrypt_res = self
            .messenger
            .decrypt_and_commit(
                &sender_user_id,
                &sender_device_id,
                encrypted,
                move |ctx, plaintext| {
                    let parsed = match ClientMessage::decode(&plaintext[..]) {
                        Ok(m) => m,
                        Err(_) => {
                            let _ = content_store::record_envelope(ctx.conn, &env_id_for_tx)?;
                            return Ok(None);
                        }
                    };
                    store_decrypted_in_tx(
                        ctx,
                        parsed,
                        &sender_uid_for_tx,
                        &sender_dev_for_tx,
                        &env_id_for_tx,
                        self_uid.as_deref(),
                        now_ms,
                    )
                    .map(Some)
                },
            )
            .await;

        let follow_up = match decrypt_res {
            Ok(Some((follow_up, logs))) => {
                for l in logs {
                    self.log(l);
                }
                Some(follow_up)
            }
            Ok(None) => {
                self.log("RECV invalid client message: failed to decode protobuf; dropped");
                None
            }
            Err(DecryptCommitError::DuplicatedMessage) => {
                self.log("RECV redelivered envelope was already processed; acked");
                self.acknowledge(envelope.id, ack);
                return;
            }
            Err(DecryptCommitError::DecryptFailed(reason)) => {
                self.log(format!("RECV decrypt failed: {reason}"));
                self.logger.decrypt_failed(reason);
                return;
            }
            Err(DecryptCommitError::DatabaseError(stage, reason)) => {
                self.log(format!("RECV {stage} not stored: {reason}"));
                self.logger
                    .database_error(stage.to_owned(), "receive".to_owned(), reason);
                return;
            }
        };

        if self.auth.generation() != session_gen {
            return;
        }

        if let Some(follow_up) = follow_up
            && let Err(e) = self
                .follow_up(follow_up, &sender_user_id, &sender_device_id)
                .await
        {
            self.log(format!("RECV FRIEND_REQUEST not stored: {e}"));
            self.logger.database_error(
                "receive".to_owned(),
                "FRIEND_REQUEST".to_owned(),
                e.to_string(),
            );
            return;
        }

        if self.auth.generation() != session_gen {
            return;
        }

        if is_prekey_msg {
            self.request_prekey_sync();
        }
        self.acknowledge(envelope.id, ack);
    }

    pub async fn route_message(
        &self,
        message: ClientMessage,
        sender_user_id: &str,
        sender_device_id: &str,
        envelope_id: &str,
    ) -> Result<(), ObscuraError> {
        let s_uid = sender_user_id.to_owned();
        let s_dev = sender_device_id.to_owned();
        let env_id = envelope_id.to_owned();
        let self_uid = self.auth.credentials().map(|c| c.user_id);
        let now_ms = (self.clock)();
        let (follow_up, logs) = self
            .db
            .write_tx(move |ctx| {
                store_decrypted_in_tx(
                    ctx,
                    message,
                    &s_uid,
                    &s_dev,
                    &env_id,
                    self_uid.as_deref(),
                    now_ms,
                )
            })
            .await?;
        for l in logs {
            self.log(l);
        }
        self.follow_up(follow_up, sender_user_id, sender_device_id)
            .await
    }

    async fn follow_up(
        &self,
        follow_up: ReceiveFollowUp,
        sender_user_id: &str,
        sender_device_id: &str,
    ) -> Result<(), ObscuraError> {
        match follow_up {
            ReceiveFollowUp::None => Ok(()),
            ReceiveFollowUp::Typing { context_id, state } => {
                match state {
                    Some(TypingState::Started) => {
                        self.typing
                            .started(&context_id, sender_user_id, sender_device_id);
                    }
                    Some(TypingState::Stopped) => {
                        self.typing.stopped(&context_id, sender_device_id);
                    }
                    None => {
                        self.log("TYPING with unspecified state; ignored");
                    }
                }
                Ok(())
            }
            ReceiveFollowUp::SyncFriendList => {
                self.sync_friend_list().await;
                Ok(())
            }
            ReceiveFollowUp::FriendReply(reply) => self.execute_pending_friend_reply(&reply).await,
        }
    }

    async fn execute_pending_friend_reply(
        &self,
        reply: &PendingFriendReply,
    ) -> Result<(), ObscuraError> {
        match reply.action {
            FriendReplyAction::Accept => {
                self.accept_friend(reply.peer_user_id.clone()).await?;
            }
            FriendReplyAction::ReplyAccept => {
                self.require_fresh_token().await?;
                self.send_friend_accept(&reply.peer_user_id).await?;
                self.log(
                    "FRIEND_REQUEST from a known peer (accepted); unchanged, acceptance replied",
                );
            }
        }
        let env_id = reply.envelope_id.clone();
        self.db
            .write_tx(move |ctx| content_store::complete_pending_friend_reply(ctx.conn, &env_id))
            .await
    }

    fn acknowledge<F>(&self, id_bytes: Vec<u8>, ack: F)
    where
        F: FnOnce(Vec<u8>) -> Result<(), ObscuraError>,
    {
        if let Err(e) = ack(id_bytes) {
            self.log(format!("RECV ack failed: {e}"));
            self.logger.ack_failed(e.to_string());
        }
        self.last_processed_at_ms
            .store((self.clock)(), Ordering::SeqCst);
        self.processed_envelopes_tx
            .send_modify(|n| *n = n.saturating_add(1));
    }

    pub(super) async fn sync_prekeys(&self) {
        let _task_guard = self.session_task_mutex.lock().await;
        let session_gen = self.auth.generation();
        let res: Result<(), ObscuraError> = async {
            self.require_fresh_token().await?;
            if self.auth.generation() != session_gen {
                return Ok(());
            }
            let counts = self.api.fetch_pre_key_counts().await?;
            if self.auth.generation() != session_gen {
                return Ok(());
            }
            let now = (self.clock)();
            let refill = prekeys::prepare_refill(&self.db, counts, now).await?;
            if !refill.is_empty() {
                self.api.upload_pre_keys(&refill.to_upload()?).await?;
            }
            if self.auth.generation() != session_gen {
                return Ok(());
            }
            prekeys::confirm_refill(&self.db, &refill, (self.clock)()).await?;
            if !refill.is_empty() {
                self.log(format!(
                    "PREKEYS uploaded (counts were {} EC, {} Kyber)",
                    counts.one_time, counts.kyber
                ));
            }
            Ok(())
        }
        .await;
        if let Err(e) = res {
            self.logger.pre_key_sync_failed(e.to_string());
        }
    }

    pub fn request_prekey_sync(&self) {
        if self.auth.credentials().is_some() {
            let _ = self.prekey_sync_tx.send(());
        }
    }
}

fn store_decrypted_in_tx(
    ctx: &mut DbContext<'_>,
    message: ClientMessage,
    sender_user_id: &str,
    sender_device_id: &str,
    envelope_id: &str,
    self_user_id: Option<&str>,
    now_ms: i64,
) -> Result<(ReceiveFollowUp, Vec<String>), ObscuraError> {
    let mut logs = Vec::new();
    match payload_disposition(message.payload.as_ref()) {
        PayloadDisposition::Content => {
            if !content_store::record_envelope(ctx.conn, envelope_id)? {
                logs.push("RECV duplicate envelope".to_owned());
                return Ok((ReceiveFollowUp::None, logs));
            }
            let sent_at = clamp_future_timestamp(message.timestamp, now_ms);
            match message.payload {
                Some(Payload::DirectMessage(dm)) => {
                    let Some(peer) =
                        resolve_peer_user_id(sender_user_id, &dm.peer_user_id, self_user_id)
                    else {
                        logs.push(
                            "RECV DIRECT_MESSAGE with blank id or invalid peer; ignored".to_owned(),
                        );
                        return Ok((ReceiveFollowUp::None, logs));
                    };
                    if dm.id.trim().is_empty() {
                        logs.push(
                            "RECV DIRECT_MESSAGE with blank id or invalid peer; ignored".to_owned(),
                        );
                    } else if content_store::can_insert_conversation(ctx.conn, &dm.id)? {
                        let item = ConversationItem::message(
                            dm.id,
                            peer,
                            sender_user_id.to_owned(),
                            sent_at,
                            dm.content,
                            None,
                        );
                        content_store::insert_conversation(ctx.conn, &item, None)?;
                        ctx.push_effect(PostCommitEffect::EntryInboxed(EntryModel::DirectMessage));
                    }
                }
                Some(Payload::Pix(pix)) => {
                    let peer =
                        resolve_peer_user_id(sender_user_id, &pix.peer_user_id, self_user_id);
                    let att = pix
                        .attachment
                        .as_ref()
                        .and_then(StoredAttachment::from_proto);
                    let (Some(peer), Some(att)) = (peer, att) else {
                        logs.push("RECV PIX with invalid fields; ignored".to_owned());
                        return Ok((ReceiveFollowUp::None, logs));
                    };
                    if pix.id.trim().is_empty() {
                        logs.push("RECV PIX with invalid fields; ignored".to_owned());
                    } else if content_store::can_insert_conversation(ctx.conn, &pix.id)? {
                        let item = ConversationItem::pix(
                            pix.id,
                            peer,
                            sender_user_id.to_owned(),
                            sent_at,
                            att.as_ref(),
                            (!pix.caption.is_empty()).then_some(pix.caption),
                            (!pix.caption_meta.is_empty()).then_some(pix.caption_meta),
                            display_duration_from_wire(pix.display_duration_secs),
                            None,
                        );
                        content_store::insert_conversation(ctx.conn, &item, Some(&att))?;
                        ctx.push_effect(PostCommitEffect::EntryInboxed(EntryModel::Pix));
                    }
                }
                Some(Payload::SeenReceipt(sr)) => {
                    let peer = resolve_peer_user_id(sender_user_id, &sr.peer_user_id, self_user_id);
                    if sr.entry_id.trim().is_empty() || peer.is_none() {
                        logs.push(
                            "RECV SEEN_RECEIPT with blank entryId or invalid peer; ignored"
                                .to_owned(),
                        );
                    } else if let Some(row) =
                        content_store::get_conversation(ctx.conn, &sr.entry_id)?
                        && Some(row.peer_user_id.as_str()) == peer.as_deref()
                        && row.author_user_id != sender_user_id
                        && row.viewed_at.is_none()
                    {
                        let raw_viewed = i64::try_from(sr.viewed_at).unwrap_or(sent_at).max(0);
                        let viewed_at = raw_viewed.min(sent_at);
                        content_store::mark_conversation_viewed(ctx.conn, &sr.entry_id, viewed_at)?;
                        ctx.push_effect(PostCommitEffect::EntryInboxed(EntryModel::Seen));
                    }
                }
                Some(Payload::Story(st)) => {
                    if st.id.trim().is_empty() {
                        logs.push("RECV STORY with blank id; ignored".to_owned());
                    } else if content_store::can_insert_story(ctx.conn, &st.id)? {
                        let att = st
                            .attachment
                            .as_ref()
                            .and_then(StoredAttachment::from_proto);
                        let item = StoryItem::new(
                            st.id,
                            sender_user_id.to_owned(),
                            sent_at,
                            st.content,
                            att.as_ref().map(StoredAttachment::as_ref),
                            (!st.caption_meta.is_empty()).then_some(st.caption_meta),
                        );
                        content_store::insert_story(ctx.conn, &item, att.as_ref())?;
                        ctx.push_effect(PostCommitEffect::EntryInboxed(EntryModel::Story));
                    }
                }
                Some(Payload::Profile(pr)) => {
                    let updated = content_store::upsert_profile_if_newer(
                        ctx.conn,
                        &ProfileItem {
                            user_id: sender_user_id.to_owned(),
                            author_device_id: sender_device_id.to_owned(),
                            updated_at: sent_at,
                            display_name: pr.display_name,
                            bio: pr.bio,
                        },
                    )?;
                    if updated {
                        ctx.push_effect(PostCommitEffect::EntryInboxed(EntryModel::Profile));
                    }
                }
                _ => {}
            }
            Ok((ReceiveFollowUp::None, logs))
        }
        PayloadDisposition::KitInternal => {
            let follow_up = apply_friend_message_in_tx(
                ctx,
                message,
                sender_user_id,
                sender_device_id,
                envelope_id,
                self_user_id,
                &mut logs,
            )?;
            Ok((follow_up, logs))
        }
        PayloadDisposition::Droppable => {
            let _ = content_store::record_envelope(ctx.conn, envelope_id)?;
            match message.payload {
                Some(Payload::TypingSignal(signal)) => {
                    if signal.context_id.trim().is_empty() {
                        Ok((ReceiveFollowUp::None, logs))
                    } else {
                        Ok((
                            ReceiveFollowUp::Typing {
                                context_id: signal.context_id,
                                state: TypingState::from_proto(signal.state),
                            },
                            logs,
                        ))
                    }
                }
                _ => {
                    logs.push("RECV unknown client message arm; ignored".to_owned());
                    Ok((ReceiveFollowUp::None, logs))
                }
            }
        }
    }
}

fn apply_friend_message_in_tx(
    ctx: &mut DbContext<'_>,
    message: ClientMessage,
    sender_user_id: &str,
    sender_device_id: &str,
    envelope_id: &str,
    self_user_id: Option<&str>,
    logs: &mut Vec<String>,
) -> Result<ReceiveFollowUp, ObscuraError> {
    let local = device_store::get_local(ctx.conn)?;
    if let Some(Payload::FriendListSync(ref sync)) = message.payload {
        apply_friend_list_sync_in_tx(
            ctx,
            sync,
            local.as_ref(),
            sender_user_id,
            sender_device_id,
            self_user_id,
            logs,
        )?;
        let _ = content_store::record_envelope(ctx.conn, envelope_id)?;
        return Ok(ReceiveFollowUp::None);
    }

    if !local.as_ref().is_some_and(LocalDevice::is_primary) {
        let arm = codec::kind(message.payload.as_ref());
        logs.push(format!("{arm} on a linked device; unchanged"));
        let _ = content_store::record_envelope(ctx.conn, envelope_id)?;
        return Ok(ReceiveFollowUp::None);
    }

    let existing = friend_store::get(ctx.conn, sender_user_id)?;
    match message.payload {
        Some(Payload::FriendRequest(req)) => match existing.as_ref().map(|f| f.status) {
            None => {
                friend_store::add(
                    ctx,
                    sender_user_id,
                    &req.username,
                    FriendStatus::PendingReceived,
                )?;
                ctx.push_effect(PostCommitEffect::FriendRequestReceived);
                let _ = content_store::record_envelope(ctx.conn, envelope_id)?;
                Ok(ReceiveFollowUp::SyncFriendList)
            }
            Some(FriendStatus::PendingSent) => {
                let reply = PendingFriendReply {
                    envelope_id: envelope_id.to_owned(),
                    peer_user_id: sender_user_id.to_owned(),
                    action: FriendReplyAction::Accept,
                };
                content_store::put_pending_friend_reply(
                    ctx.conn,
                    &reply.envelope_id,
                    &reply.peer_user_id,
                    reply.action.clone(),
                )?;
                Ok(ReceiveFollowUp::FriendReply(reply))
            }
            Some(FriendStatus::Accepted) => {
                let reply = PendingFriendReply {
                    envelope_id: envelope_id.to_owned(),
                    peer_user_id: sender_user_id.to_owned(),
                    action: FriendReplyAction::ReplyAccept,
                };
                content_store::put_pending_friend_reply(
                    ctx.conn,
                    &reply.envelope_id,
                    &reply.peer_user_id,
                    reply.action.clone(),
                )?;
                Ok(ReceiveFollowUp::FriendReply(reply))
            }
            Some(FriendStatus::PendingReceived) => {
                logs.push(
                    "FRIEND_REQUEST from a known peer (pending_received); unchanged".to_owned(),
                );
                let _ = content_store::record_envelope(ctx.conn, envelope_id)?;
                Ok(ReceiveFollowUp::None)
            }
        },
        Some(Payload::FriendAccept(_)) => {
            if existing.as_ref().map(|f| f.status) == Some(FriendStatus::PendingSent) {
                friend_store::update_status(ctx, sender_user_id, FriendStatus::Accepted)?;
                let _ = content_store::record_envelope(ctx.conn, envelope_id)?;
                Ok(ReceiveFollowUp::SyncFriendList)
            } else {
                logs.push("FRIEND_ACCEPT without a pending request; ignored".to_owned());
                let _ = content_store::record_envelope(ctx.conn, envelope_id)?;
                Ok(ReceiveFollowUp::None)
            }
        }
        _ => {
            let _ = content_store::record_envelope(ctx.conn, envelope_id)?;
            Ok(ReceiveFollowUp::None)
        }
    }
}

fn apply_friend_list_sync_in_tx(
    ctx: &mut DbContext<'_>,
    sync: &client::FriendListSync,
    local: Option<&LocalDevice>,
    sender_user_id: &str,
    sender_device_id: &str,
    self_user_id: Option<&str>,
    logs: &mut Vec<String>,
) -> Result<(), ObscuraError> {
    let current_version = friend_store::version(ctx.conn)?;
    let decoded_friends: Option<Vec<Friend>> =
        sync.friends.iter().map(Friend::from_proto).collect();
    let reason = if local.is_none_or(LocalDevice::is_primary) {
        Some("this device is not a linked device".to_owned())
    } else if Some(sender_user_id) != self_user_id
        || sender_device_id != local.unwrap().primary_device_id
    {
        Some("not from this account's primary".to_owned())
    } else if sync.version <= current_version {
        Some(format!("version {} is not newer", sync.version))
    } else if decoded_friends.is_none() {
        Some("it has an invalid friend record".to_owned())
    } else {
        None
    };

    if let Some(reason) = reason {
        logs.push(format!("FRIEND_LIST_SYNC ignored: {reason}"));
        return Ok(());
    }

    friend_store::replace(
        ctx,
        &FriendList {
            version: sync.version,
            friends: decoded_friends.unwrap_or_default(),
        },
    )
}

fn resolve_peer_user_id(
    sender_user_id: &str,
    claimed_peer_user_id: &str,
    self_user_id: Option<&str>,
) -> Option<String> {
    if sender_user_id.trim().is_empty() {
        return None;
    }
    if Some(sender_user_id) == self_user_id {
        if !claimed_peer_user_id.trim().is_empty() && Some(claimed_peer_user_id) != self_user_id {
            Some(claimed_peer_user_id.to_owned())
        } else {
            None
        }
    } else if !claimed_peer_user_id.trim().is_empty()
        && Some(claimed_peer_user_id) != self_user_id
        && claimed_peer_user_id != sender_user_id
    {
        None
    } else {
        Some(sender_user_id.to_owned())
    }
}
