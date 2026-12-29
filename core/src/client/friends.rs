use rusqlite::Connection;

use crate::crypto::safety_number;
use crate::error::ObscuraError;
use crate::proto::client::{ClientMessage, FriendAccept, FriendRequest, client_message::Payload};
use crate::store::signal_store::SignalStore;
use crate::store::{
    DbContext, PostCommitEffect, device_store, friend_store, identity_store, outbox,
};
use crate::types::{FriendStatus, MAX_EPHEMERAL_AGE_MS};

use super::ObscuraClient;

impl ObscuraClient {
    pub(super) async fn accept_friend_impl(&self, user_id: String) -> Result<(), ObscuraError> {
        self.require_primary().await?;
        let now = (self.clock)();
        self.db
            .write_tx(
                move |ctx| match friend_store::get(ctx.conn, &user_id)?.map(|f| f.status) {
                    Some(FriendStatus::PendingReceived) => accept_in_tx(ctx, &user_id, now),
                    Some(FriendStatus::Accepted) => Ok(()),
                    Some(FriendStatus::PendingSent) | None => Err(ObscuraError::invalid_arg(
                        "No friend request from this user",
                    )),
                },
            )
            .await
    }

    pub(super) async fn remove_friend_impl(&self, user_id: String) -> Result<(), ObscuraError> {
        self.require_primary().await?;
        let now = (self.clock)();
        self.db
            .write_tx(move |ctx| {
                friend_store::remove(ctx, &user_id, now)?;
                device_store::remove_by_user(ctx.conn, &user_id)
            })
            .await
    }

    pub(super) async fn safety_number_impl(&self, user_id: String) -> Result<String, ObscuraError> {
        let self_creds = self.auth.require_credentials()?;
        let uid = user_id.clone();
        let (local_key, remote_key) = self
            .db
            .read(move |conn| {
                require_friend(conn, &uid)?;
                let (local, _) = SignalStore::get_local_identity(conn)?
                    .ok_or_else(|| ObscuraError::storage("Identity not initialized"))?;
                let remote = identity_store::identity_key(conn, &uid)?.ok_or_else(|| {
                    ObscuraError::invalid_arg("No identity key is known for this user yet")
                })?;
                Ok((*local.identity_key(), remote))
            })
            .await?;
        crate::runtime::spawn_blocking(move || {
            safety_number::safety_number(&self_creds.user_id, &local_key, &user_id, &remote_key)
        })
        .await
        .map_err(|e| ObscuraError::storage(e.to_string()))?
    }

    pub async fn befriend(
        &self,
        target_user_id: &str,
        target_username: &str,
    ) -> Result<(), ObscuraError> {
        let self_creds = self.require_primary().await?;
        if target_user_id == self_creds.user_id {
            return Err(ObscuraError::invalid_arg("Cannot befriend yourself"));
        }
        let user_id = target_user_id.to_owned();
        let username = target_username.to_owned();
        let now = (self.clock)();
        let request = ClientMessage {
            timestamp: now.max(0) as u64,
            payload: Some(Payload::FriendRequest(FriendRequest {
                username: self_creds.username,
            })),
        };
        self.db
            .write_tx(move |ctx| {
                match friend_store::get(ctx.conn, &user_id)?.map(|f| f.status) {
                    Some(FriendStatus::Accepted) => return Ok(()),
                    Some(FriendStatus::PendingReceived) => {
                        return accept_in_tx(ctx, &user_id, now);
                    }
                    Some(FriendStatus::PendingSent) => {}
                    None => {
                        friend_store::add(
                            ctx,
                            &user_id,
                            &username,
                            FriendStatus::PendingSent,
                            now,
                        )?;
                    }
                }
                outbox::enqueue(ctx, [&user_id], &request, now + MAX_EPHEMERAL_AGE_MS)
            })
            .await
    }

    /// Applies a local trust change to friend `user_id`. Trust lives only on this device, so
    /// nothing is synced; `on_friends_changed` fires when the friend's `identity` changed.
    pub(super) async fn update_identity(
        &self,
        user_id: String,
        update: fn(&Connection, &str) -> Result<bool, ObscuraError>,
    ) -> Result<(), ObscuraError> {
        self.db
            .write_tx(move |ctx| {
                require_friend(ctx.conn, &user_id)?;
                if update(ctx.conn, &user_id)? {
                    ctx.push_effect(PostCommitEffect::FriendsChanged);
                }
                Ok(())
            })
            .await
    }
}

/// Accepts a known friend and owes them the acceptance, which also answers a request repeated
/// by someone already accepted.
pub(super) fn accept_in_tx(
    ctx: &DbContext<'_>,
    user_id: &str,
    now_ms: i64,
) -> Result<(), ObscuraError> {
    let acceptance = ClientMessage {
        timestamp: now_ms.max(0) as u64,
        payload: Some(Payload::FriendAccept(FriendAccept {})),
    };
    outbox::enqueue(
        ctx,
        [&user_id.to_owned()],
        &acceptance,
        now_ms + MAX_EPHEMERAL_AGE_MS,
    )?;
    friend_store::accept(ctx, user_id, now_ms)
}

fn require_friend(conn: &Connection, user_id: &str) -> Result<(), ObscuraError> {
    match friend_store::get(conn, user_id)? {
        Some(_) => Ok(()),
        None => Err(ObscuraError::invalid_arg("Not a friend")),
    }
}
