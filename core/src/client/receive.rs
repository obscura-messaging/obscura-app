use std::sync::atomic::Ordering;

use prost::Message as _;

use crate::crypto::prekeys;
use crate::error::ObscuraError;
use crate::messaging::messenger::DecryptCommitError;
use crate::proto::client::{
    self, ClientMessage, EncryptedMessage, client_message::Payload, encrypted_message,
};
use crate::proto::server::Envelope;
use crate::store::content_store;
use crate::store::device_store::{self, LocalDevice};
use crate::store::friend_store::{self, FriendList};
use crate::store::{DbContext, PostCommitEffect};
use crate::types::{
    ConversationItem, EntryModel, Friend, FriendStatus, ProfileItem, StoredAttachment, StoryItem,
    TypingState, clamp_future_timestamp, display_duration_from_wire,
};
use crate::wire::codec::{self, PayloadDisposition, payload_disposition};
use crate::wire::uuid_codec::uuid_string;

use super::{ObscuraClient, friends};

struct Typing {
    context_id: String,
    state: Option<TypingState>,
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
        match self
            .db
            .read(move |conn| content_store::contains_envelope(conn, &env_id_check))
            .await
        {
            Ok(true) => {
                self.acknowledge(envelope.id, ack);
                return;
            }
            Ok(false) => {}
            Err(e) => {
                self.log(format!("RECV duplicate lookup failed: {e}"));
                self.logger.database_error(
                    "content".to_owned(),
                    "containsEnvelope".to_owned(),
                    e.to_string(),
                );
                return;
            }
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

        let typing = match decrypt_res {
            Ok(Some((typing, logs))) => {
                for l in logs {
                    self.log(l);
                }
                typing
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

        if let Some(typing) = typing {
            self.observe_typing(typing, &sender_user_id, &sender_device_id);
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
        let (typing, logs) = self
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
        if let Some(typing) = typing {
            self.observe_typing(typing, sender_user_id, sender_device_id);
        }
        Ok(())
    }

    fn observe_typing(&self, typing: Typing, sender_user_id: &str, sender_device_id: &str) {
        let Typing { context_id, state } = typing;
        match state {
            Some(TypingState::Started) => {
                self.typing
                    .started(&context_id, sender_user_id, sender_device_id);
            }
            Some(TypingState::Stopped) => self.typing.stopped(&context_id, sender_device_id),
            None => self.log("TYPING with unspecified state; ignored"),
        }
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
) -> Result<(Option<Typing>, Vec<String>), ObscuraError> {
    let mut logs = Vec::new();
    if !content_store::record_envelope(ctx.conn, envelope_id)? {
        logs.push("RECV duplicate envelope".to_owned());
        return Ok((None, logs));
    }
    match payload_disposition(message.payload.as_ref()) {
        PayloadDisposition::Content => {
            let sent_at = clamp_future_timestamp(message.timestamp, now_ms);
            match message.payload {
                Some(Payload::DirectMessage(dm)) => {
                    let Some(peer) =
                        resolve_peer_user_id(sender_user_id, &dm.peer_user_id, self_user_id)
                    else {
                        logs.push(
                            "RECV DIRECT_MESSAGE with blank id or invalid peer; ignored".to_owned(),
                        );
                        return Ok((None, logs));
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
                        return Ok((None, logs));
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
            Ok((None, logs))
        }
        PayloadDisposition::KitInternal => {
            apply_friend_message_in_tx(
                ctx,
                message,
                sender_user_id,
                sender_device_id,
                self_user_id,
                now_ms,
                &mut logs,
            )?;
            Ok((None, logs))
        }
        PayloadDisposition::Droppable => match message.payload {
            Some(Payload::TypingSignal(signal)) => {
                if signal.context_id.trim().is_empty() {
                    Ok((None, logs))
                } else {
                    Ok((
                        Some(Typing {
                            context_id: signal.context_id,
                            state: TypingState::from_proto(signal.state),
                        }),
                        logs,
                    ))
                }
            }
            _ => {
                logs.push("RECV unknown client message arm; ignored".to_owned());
                Ok((None, logs))
            }
        },
    }
}

fn apply_friend_message_in_tx(
    ctx: &mut DbContext<'_>,
    message: ClientMessage,
    sender_user_id: &str,
    sender_device_id: &str,
    self_user_id: Option<&str>,
    now_ms: i64,
    logs: &mut Vec<String>,
) -> Result<(), ObscuraError> {
    let local = device_store::get_local(ctx.conn)?;
    if let Some(Payload::FriendListSync(ref sync)) = message.payload {
        return apply_friend_list_sync_in_tx(
            ctx,
            sync,
            local.as_ref(),
            sender_user_id,
            sender_device_id,
            self_user_id,
            logs,
        );
    }

    if !local.as_ref().is_some_and(LocalDevice::is_primary) {
        let arm = codec::kind(message.payload.as_ref());
        logs.push(format!("{arm} on a linked device; unchanged"));
        return Ok(());
    }

    let status = friend_store::get(ctx.conn, sender_user_id)?.map(|f| f.status);
    match (message.payload, status) {
        (Some(Payload::FriendRequest(req)), None) => {
            friend_store::add(
                ctx,
                sender_user_id,
                &req.username,
                FriendStatus::PendingReceived,
                now_ms,
            )?;
            ctx.push_effect(PostCommitEffect::FriendRequestReceived);
        }
        (
            Some(Payload::FriendRequest(_)),
            Some(FriendStatus::PendingSent | FriendStatus::Accepted),
        ) => friends::accept_in_tx(ctx, sender_user_id, now_ms)?,
        (Some(Payload::FriendRequest(_)), Some(FriendStatus::PendingReceived)) => {
            logs.push("FRIEND_REQUEST from a known peer (pending_received); unchanged".to_owned());
        }
        (Some(Payload::FriendAccept(_)), Some(FriendStatus::PendingSent)) => {
            friend_store::accept(ctx, sender_user_id, now_ms)?;
        }
        (Some(Payload::FriendAccept(_)), _) => {
            logs.push("FRIEND_ACCEPT without a pending request; ignored".to_owned());
        }
        _ => {}
    }
    Ok(())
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
