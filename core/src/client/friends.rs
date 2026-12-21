use crate::crypto::safety_number;
use crate::error::ObscuraError;
use crate::proto::client::{
    ClientMessage, FriendAccept, FriendListSync, FriendRequest, client_message::Payload,
};
use crate::store::device_store;
use crate::store::friend_store;
use crate::store::signal_store::SignalStore;
use crate::store::{PostCommitEffect, identity_store};
use crate::types::{Friend, FriendStatus, SubmissionStatus};

use super::ObscuraClient;

impl ObscuraClient {
    pub(super) async fn accept_friend_impl(&self, user_id: String) -> Result<(), ObscuraError> {
        self.require_primary().await?;
        let uid = user_id.clone();
        let exists = self
            .db
            .read(move |conn| friend_store::get(conn, &uid))
            .await?;
        if exists.is_none() {
            return Err(ObscuraError::invalid_arg(
                "No friend request from this user",
            ));
        }
        self.send_friend_accept(&user_id).await?;
        let uid = user_id.clone();
        let updated = self
            .db
            .write_tx(move |ctx| friend_store::update_status(ctx, &uid, FriendStatus::Accepted))
            .await?;
        if updated {
            self.sync_friend_list().await;
        }
        Ok(())
    }

    pub(super) async fn remove_friend_impl(&self, user_id: String) -> Result<(), ObscuraError> {
        self.require_primary().await?;
        let uid = user_id.clone();
        let removed = self
            .db
            .write_tx(move |ctx| {
                let rem = friend_store::remove(ctx, &uid)?;
                device_store::remove_by_user(ctx.conn, &uid)?;
                Ok(rem)
            })
            .await?;
        if removed {
            self.sync_friend_list().await;
        }
        Ok(())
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
        let uid = target_user_id.to_owned();
        let uname = target_username.to_owned();
        let existing = self
            .db
            .write_tx(move |ctx| friend_store::prepare_request(ctx, &uid, &uname))
            .await?;

        match existing.as_ref().map(|f| f.status) {
            Some(FriendStatus::Accepted) => return Ok(()),
            Some(FriendStatus::PendingReceived) => {
                return self.accept_friend(target_user_id.to_owned()).await;
            }
            Some(FriendStatus::PendingSent) | None => {}
        }

        let req_msg = ClientMessage {
            timestamp: (self.clock)().max(0) as u64,
            payload: Some(Payload::FriendRequest(FriendRequest {
                username: self_creds.username,
            })),
        };
        if let Err(e) = self.sender.send_or_throw(target_user_id, &req_msg).await {
            if existing.is_none() {
                let uid = target_user_id.to_owned();
                let _ = self
                    .db
                    .write_tx(move |ctx| friend_store::remove_pending_request(ctx, &uid))
                    .await;
            }
            return Err(e);
        }
        if existing.is_none() {
            self.sync_friend_list().await;
        }
        Ok(())
    }

    pub(super) async fn send_friend_accept(&self, user_id: &str) -> Result<(), ObscuraError> {
        let msg = ClientMessage {
            timestamp: (self.clock)().max(0) as u64,
            payload: Some(Payload::FriendAccept(FriendAccept {})),
        };
        self.sender.send_or_throw(user_id, &msg).await
    }

    pub(super) async fn sync_friend_list(&self) {
        let res: Result<(), ObscuraError> = async {
            let self_creds = self.require_fresh_token().await?;
            let list = self.db.read(friend_store::list).await?;
            let msg = ClientMessage {
                timestamp: (self.clock)().max(0) as u64,
                payload: Some(Payload::FriendListSync(FriendListSync {
                    version: list.version,
                    friends: list.friends.iter().map(Friend::to_proto).collect(),
                })),
            };
            let results = self.sender.send_one(&self_creds.user_id, &msg).await;
            for r in results {
                if r.status != SubmissionStatus::Accepted {
                    self.log(format!(
                        "FRIEND_LIST_SYNC v{} not accepted by an own device: {}",
                        list.version,
                        r.failure_reason()
                    ));
                }
            }
            Ok(())
        }
        .await;
        if let Err(e) = res {
            self.log(format!("FRIEND_LIST_SYNC not sent: {e}"));
        }
    }

    /// Applies a local trust change to friend `user_id`. Trust lives only on this device, so
    /// nothing is synced; `on_friends_changed` fires when the friend's `identity` changed.
    pub(super) async fn update_identity(
        &self,
        user_id: String,
        update: fn(&rusqlite::Connection, &str) -> Result<bool, ObscuraError>,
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

fn require_friend(conn: &rusqlite::Connection, user_id: &str) -> Result<(), ObscuraError> {
    match friend_store::get(conn, user_id)? {
        Some(_) => Ok(()),
        None => Err(ObscuraError::invalid_arg("Not a friend")),
    }
}
