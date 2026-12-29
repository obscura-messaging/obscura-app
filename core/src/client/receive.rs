use std::sync::atomic::Ordering;

use prost::Message as _;

use crate::crypto::prekeys;
use crate::entry::Entry;
use crate::error::ObscuraError;
use crate::lifecycle::GenericNotice;
use crate::messaging::messenger::DecryptCommitError;
use crate::proto::client::{ClientMessage, EncryptedMessage, encrypted_message};
use crate::proto::server::Envelope;
use crate::store::{DbContext, PostCommitEffect, content_store, device_store, friend_store};
use crate::types::{ClientEvent, ContentKind, FriendStatus, TypingState};
use crate::wire::uuid_codec::uuid_string;

use super::{ObscuraClient, friends};

mod incoming;

use incoming::{
    FriendAction, FriendMessage, Incoming, Origin, Receipt, Rejected, Typing, interpret,
};

/// What became of a decrypted message. Typing is announced once the transaction has committed,
/// as it is never stored.
type Outcome = Result<Option<Typing>, Rejected>;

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
        let (Some(envelope_id), Some(user_id), Some(device_id)) = (
            uuid_string(&envelope.id),
            uuid_string(&envelope.sender_user_id),
            uuid_string(&envelope.sender_device_id),
        ) else {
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
                self.log.host().database_error(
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
                self.log.host().decrypt_failed(e.to_string());
                return;
            }
        };
        let is_prekey_msg = encrypted.r#type == encrypted_message::Type::PrekeyMessage as i32;

        let from = self.origin(user_id, device_id);
        let from_in_tx = from.clone();
        let decrypt_res = self
            .messenger
            .decrypt_and_commit(
                &from.user_id,
                &from.device_id,
                encrypted,
                move |ctx, plaintext| match ClientMessage::decode(&plaintext[..]) {
                    Ok(message) => receive_in_tx(ctx, message, &envelope_id, &from_in_tx),
                    Err(_) => {
                        content_store::record_envelope(ctx.conn, &envelope_id, from_in_tx.now_ms)?;
                        Ok(Err(Rejected::Undecodable))
                    }
                },
            )
            .await;

        let typing = match decrypt_res {
            Ok(outcome) => self.log_rejected(outcome),
            Err(DecryptCommitError::DuplicatedMessage) => {
                self.log("RECV redelivered envelope was already processed; acked");
                self.acknowledge(envelope.id, ack);
                return;
            }
            Err(DecryptCommitError::DecryptFailed(reason)) => {
                self.log(format!("RECV decrypt failed: {reason}"));
                self.log.host().decrypt_failed(reason);
                return;
            }
            Err(DecryptCommitError::DatabaseError(stage, reason)) => {
                self.log(format!("RECV {stage} not stored: {reason}"));
                self.log
                    .host()
                    .database_error(stage.to_owned(), "receive".to_owned(), reason);
                return;
            }
        };

        if self.auth.generation() != session_gen {
            return;
        }

        if let Some(typing) = typing {
            self.observe_typing(typing, &from);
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
        let from = self.origin(sender_user_id.to_owned(), sender_device_id.to_owned());
        let from_in_tx = from.clone();
        let envelope_id = envelope_id.to_owned();
        let outcome = self
            .db
            .write_tx(move |ctx| receive_in_tx(ctx, message, &envelope_id, &from_in_tx))
            .await?;
        if let Some(typing) = self.log_rejected(outcome) {
            self.observe_typing(typing, &from);
        }
        Ok(())
    }

    fn origin(&self, user_id: String, device_id: String) -> Origin {
        Origin {
            user_id,
            device_id,
            own_user_id: self.auth.credentials().map(|c| c.user_id),
            now_ms: (self.clock)(),
        }
    }

    fn log_rejected(&self, outcome: Outcome) -> Option<Typing> {
        outcome.unwrap_or_else(|rejected| {
            if let Some(line) = rejected.log() {
                self.log(line);
            }
            None
        })
    }

    fn observe_typing(&self, typing: Typing, from: &Origin) {
        let Typing { context_id, state } = typing;
        match state {
            TypingState::Started => {
                self.typing
                    .started(&context_id, &from.user_id, &from.device_id);
            }
            TypingState::Stopped => self.typing.stopped(&context_id, &from.device_id),
        }
    }

    fn acknowledge<F>(&self, id_bytes: Vec<u8>, ack: F)
    where
        F: FnOnce(Vec<u8>) -> Result<(), ObscuraError>,
    {
        if let Err(e) = ack(id_bytes) {
            self.log(format!("RECV ack failed: {e}"));
            self.log.host().ack_failed(e.to_string());
        }
        self.last_processed_at_ms
            .store((self.clock)(), Ordering::SeqCst);
        self.processed_envelopes_tx
            .send_modify(|n| *n = n.saturating_add(1));
    }

    /// Runs apart from receiving, which a slow server must not hold up.
    pub(super) async fn sync_prekeys(&self) {
        let sync = self.prekey_sync.run(async {
            let session_gen = self.auth.generation();
            self.auth.require_fresh_token().await?;
            let counts = self.api.fetch_pre_key_counts().await?;
            if self.auth.generation() != session_gen {
                return Ok(());
            }
            let refill = prekeys::prepare_refill(&self.db, counts, (self.clock)()).await?;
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
            Ok::<_, ObscuraError>(())
        });
        if let Some(Err(e)) = sync.await {
            self.log.host().pre_key_sync_failed(e.to_string());
        }
    }

    pub fn request_prekey_sync(&self) {
        if self.auth.credentials().is_some() {
            let _ = self.prekey_sync_tx.send(());
        }
    }
}

fn receive_in_tx(
    ctx: &DbContext<'_>,
    message: ClientMessage,
    envelope_id: &str,
    from: &Origin,
) -> Result<Outcome, ObscuraError> {
    if !content_store::record_envelope(ctx.conn, envelope_id, from.now_ms)? {
        return Ok(Err(Rejected::Duplicate));
    }
    match interpret(message, from) {
        Ok(incoming) => apply(ctx, incoming, from),
        Err(rejected) => Ok(Err(rejected)),
    }
}

fn apply(ctx: &DbContext<'_>, incoming: Incoming, from: &Origin) -> Result<Outcome, ObscuraError> {
    match incoming {
        Incoming::Entry(entry) => store_entry(ctx, &entry)?,
        Incoming::Receipt(Receipt {
            author_user_id,
            wire_id,
            peer_user_id,
            viewed_at,
        }) => {
            if content_store::apply_receipt(
                ctx.conn,
                &author_user_id,
                &wire_id,
                &peer_user_id,
                viewed_at,
            )? {
                ctx.push_event(ClientEvent::ContentReceived {
                    kind: ContentKind::Seen,
                });
            }
        }
        Incoming::Profile(profile) => {
            if content_store::upsert_profile_if_newer(ctx.conn, &profile)? {
                ctx.push_event(ClientEvent::ContentReceived {
                    kind: ContentKind::Profile,
                });
            }
        }
        Incoming::Friendship(message) => return apply_friend_message(ctx, message, &from.user_id),
        Incoming::FriendList(sync) => {
            let local = device_store::get_local(ctx.conn)?;
            let current_version = friend_store::version(ctx.conn)?;
            match sync.decide(from, local.as_ref(), current_version) {
                Ok(list) => friend_store::replace(ctx, &list, from.now_ms)?,
                Err(rejected) => return Ok(Err(rejected)),
            }
        }
        Incoming::Typing(typing) => return Ok(Ok(Some(typing))),
    }
    Ok(Ok(None))
}

fn store_entry(ctx: &DbContext<'_>, entry: &Entry) -> Result<(), ObscuraError> {
    if content_store::insert_entry(ctx.conn, entry)?.is_some() {
        let kind = entry.body.kind().content_kind();
        ctx.push_event(ClientEvent::ContentReceived { kind });
        if let Some(notice) = GenericNotice::for_content(kind)
            && friend_store::is_accepted(ctx.conn, &entry.author_user_id)?
        {
            ctx.push_effect(PostCommitEffect::Notice(notice));
        }
    }
    Ok(())
}

fn apply_friend_message(
    ctx: &DbContext<'_>,
    message: FriendMessage,
    user_id: &str,
) -> Result<Outcome, ObscuraError> {
    if !device_store::get_local(ctx.conn)?.is_some_and(|device| device.is_primary()) {
        return Ok(Err(Rejected::FriendshipOnLinkedDevice(message.kind())));
    }
    let status = friend_store::get(ctx.conn, user_id)?.map(|f| f.status);
    match message.decide(status) {
        Ok(FriendAction::AddRequest { username }) => {
            friend_store::add(ctx, user_id, &username, FriendStatus::PendingReceived)?;
            ctx.push_effect(PostCommitEffect::Notice(GenericNotice::NewFriendRequest));
        }
        Ok(FriendAction::Reciprocate) => friends::accept_in_tx(ctx, user_id)?,
        Ok(FriendAction::MarkAccepted) => friend_store::accept(ctx, user_id)?,
        Err(rejected) => return Ok(Err(rejected)),
    }
    Ok(Ok(None))
}
