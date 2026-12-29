mod support;

use std::sync::Arc;
use std::time::Duration;

use obscura_core::error::ObscuraError;
use obscura_core::network::transport::{HttpResponse, SessionStorage};
use obscura_core::types::{
    AuthState, ConnectionState, ContentKind, ConversationContent, FriendIdentity, FriendStatus,
    IdentityVerification, LoginScenario, MediaType,
};
use obscura_core::wire::uuid_codec::{uuid_string, uuid_to_bytes};
use obscura_core::{GenericNotice, ObscuraClient, PushDrainOutcome};
use uuid::Uuid;

use support::*;

#[tokio::test]
async fn connect_completes_when_socket_opens_before_open_websocket_returns() {
    let server = FakeServerTransport::default();
    server.state.lock().unwrap().open_synchronously = true;
    let alice = make_client(&server, "Alice Phone", None);
    alice
        .client
        .register("alice".to_owned(), "secret123".to_owned())
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(5), alice.client.connect())
        .await
        .expect("connect must not miss an open that lands before it subscribes")
        .unwrap();
    assert_eq!(alice.client.connection_state(), ConnectionState::Connected);

    alice.client.shutdown().await;
}

#[tokio::test]
async fn registration_and_login_scenarios() {
    let server = FakeServerTransport::default();
    let temp = tempfile::tempdir().unwrap();

    // Register Alice primary
    let alice_primary = make_client(
        &server,
        "Alice Phone",
        Some(temp.path().join("alice1").to_string_lossy().into_owned()),
    );
    alice_primary
        .client
        .register("alice".to_owned(), "secret123".to_owned())
        .await
        .unwrap();
    assert_eq!(alice_primary.client.auth_state(), AuthState::Authenticated);
    assert!(alice_primary.client.is_primary().await.unwrap());
    assert_eq!(
        make_client(&server, "Other Phone", None)
            .client
            .register("alice".to_owned(), "secret456".to_owned())
            .await,
        Err(ObscuraError::invalid_arg("That username is taken"))
    );
    alice_primary.client.connect().await.unwrap();
    assert_eq!(
        alice_primary.client.connection_state(),
        ConnectionState::Connected
    );

    // Login outcomes on unprovisioned client (Alice iPad)
    let alice_ipad = make_client(
        &server,
        "Alice iPad",
        Some(temp.path().join("alice2").to_string_lossy().into_owned()),
    );
    assert_eq!(
        alice_ipad
            .client
            .login("alice".to_owned(), "wrongpass".to_owned())
            .await
            .unwrap(),
        LoginScenario::InvalidCredentials
    );
    assert_eq!(
        alice_ipad
            .client
            .login("alice".to_owned(), "secret123".to_owned())
            .await
            .unwrap(),
        LoginScenario::LinkRequired
    );

    // Link, list devices, unlink, then verify DeviceMismatch on subsequent login
    let link_req = alice_ipad
        .client
        .begin_link(
            "alice".to_owned(),
            "secret123".to_owned(),
            "Alice iPad".to_owned(),
        )
        .await
        .unwrap();
    alice_primary
        .client
        .approve_link(link_req.code())
        .await
        .unwrap();
    alice_ipad.client.complete_link(link_req).await.unwrap();

    let own_devices = alice_primary.client.devices().await.unwrap();
    assert_eq!(own_devices.len(), 2);
    let ipad_dev_id = alice_ipad.client.device_id().unwrap();
    alice_primary
        .client
        .unlink_device(ipad_dev_id)
        .await
        .unwrap();

    // Now if Alice iPad logs out and tries to log back in, server returns 409 -> DeviceMismatch
    alice_ipad.client.logout().await.unwrap();
    assert_eq!(
        alice_ipad
            .client
            .login("alice".to_owned(), "secret123".to_owned())
            .await
            .unwrap(),
        LoginScenario::DeviceMismatch
    );

    alice_primary.client.shutdown().await;
    alice_ipad.client.shutdown().await;
}

#[tokio::test]
async fn device_linking_transfers_identity_friends_and_history_sync() {
    let server = FakeServerTransport::default();
    let temp = tempfile::tempdir().unwrap();

    let alice_primary = make_client(
        &server,
        "Alice Phone",
        Some(temp.path().join("alice1").to_string_lossy().into_owned()),
    );
    alice_primary
        .client
        .register("alice".to_owned(), "secret123".to_owned())
        .await
        .unwrap();
    alice_primary.client.connect().await.unwrap();

    let bob = make_client(
        &server,
        "Bob Phone",
        Some(temp.path().join("bob").to_string_lossy().into_owned()),
    );
    bob.client
        .register("bob".to_owned(), "secret456".to_owned())
        .await
        .unwrap();
    bob.client.connect().await.unwrap();

    let bob_code = bob.client.friend_code().unwrap();
    alice_primary
        .client
        .add_friend_by_code(bob_code)
        .await
        .unwrap();

    let alice_uid = alice_primary.client.user_id().unwrap();
    let bob_uid = bob.client.user_id().unwrap();

    wait_until(|| {
        *bob.listener.friend_requests_received.lock().unwrap() == 1
            && futures::executor::block_on(bob.client.get_friends())
                .unwrap()
                .iter()
                .any(|f| f.user_id == alice_uid && f.status == FriendStatus::PendingReceived)
    })
    .await;
    assert_eq!(*bob.listener.friend_requests_received.lock().unwrap(), 1);

    bob.client.accept_friend(alice_uid.clone()).await.unwrap();
    wait_until(|| {
        futures::executor::block_on(alice_primary.client.get_friends())
            .unwrap()
            .iter()
            .any(|f| f.user_id == bob_uid && f.status == FriendStatus::Accepted)
    })
    .await;

    // Alice sends a message and updates profile before linking her iPad
    alice_primary
        .client
        .send_message(bob_uid.clone(), "Hello before link!".to_owned())
        .await
        .unwrap();
    alice_primary
        .client
        .update_profile("Alice Wonderland".to_owned(), "Curiouser".to_owned())
        .await
        .unwrap();

    // Link Alice iPad with approval from Alice Phone
    let alice_ipad = link_secondary_device(
        &server,
        &alice_primary,
        "alice",
        "secret123",
        "Alice iPad",
        Some(temp.path().join("alice2").to_string_lossy().into_owned()),
    )
    .await;

    assert_eq!(alice_ipad.client.auth_state(), AuthState::Authenticated);
    assert!(!alice_ipad.client.is_primary().await.unwrap());
    assert_eq!(alice_ipad.client.get_friends().await.unwrap().len(), 1);
    assert_eq!(
        alice_ipad
            .client
            .get_conversation_items()
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        alice_ipad.client.get_conversation_items().await.unwrap()[0].content,
        ConversationContent::Message {
            text: "Hello before link!".to_owned(),
        }
    );
    assert_eq!(alice_ipad.client.get_profiles().await.unwrap().len(), 1);

    // Bob sends a message to Alice -> fanout discovers Alice iPad via device_mismatches and delivers to both!
    bob.client
        .send_message(alice_uid.clone(), "Hi both devices!".to_owned())
        .await
        .unwrap();

    wait_until(|| {
        futures::executor::block_on(alice_primary.client.get_conversation_items())
            .unwrap()
            .len()
            == 2
            && futures::executor::block_on(alice_ipad.client.get_conversation_items())
                .unwrap()
                .len()
                == 2
    })
    .await;

    alice_primary.client.shutdown().await;
    alice_ipad.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn cancel_link_aborts_pending_link() {
    let server = FakeServerTransport::default();
    let alice_primary = make_client(&server, "Alice Phone", None);
    alice_primary
        .client
        .register("alice".to_owned(), "secret123".to_owned())
        .await
        .unwrap();

    let alice_ipad = make_client(&server, "Alice iPad", None);

    // Cancel while complete_link is actively waiting for approval.
    let req_to_cancel = alice_ipad
        .client
        .begin_link(
            "alice".to_owned(),
            "secret123".to_owned(),
            "Alice iPad".to_owned(),
        )
        .await
        .unwrap();
    let ipad_clone = Arc::clone(&alice_ipad.client);
    let link_task =
        obscura_core::runtime::spawn(async move { ipad_clone.complete_link(req_to_cancel).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    alice_ipad.client.cancel_link().await;
    let cancel_res = link_task.await.unwrap();
    assert!(matches!(cancel_res, Err(ObscuraError::LinkFailed { .. })));

    // A cancel that lands before complete_link starts still cancels the request.
    let req_cancelled_early = alice_ipad
        .client
        .begin_link(
            "alice".to_owned(),
            "secret123".to_owned(),
            "Alice iPad".to_owned(),
        )
        .await
        .unwrap();
    alice_ipad.client.cancel_link().await;
    let early_res = tokio::time::timeout(
        Duration::from_secs(5),
        alice_ipad.client.complete_link(req_cancelled_early),
    )
    .await
    .expect("complete_link on a cancelled request must not wait for approval");
    assert!(matches!(early_res, Err(ObscuraError::LinkFailed { .. })));

    alice_primary.client.shutdown().await;
    alice_ipad.client.shutdown().await;
}

#[tokio::test]
async fn crossed_friend_requests_accept_and_owe_the_reply() {
    let server = FakeServerTransport::default();
    let alice = registered(&server, "Alice").await;
    let bob = registered(&server, "Bob").await;
    let alice_uid = alice.client.user_id().unwrap();
    let bob_uid = bob.client.user_id().unwrap();
    let alice_is = async |status| {
        assert!(eventually(async || friend_status(&bob, &alice_uid).await == Some(status)).await);
    };

    alice
        .client
        .add_friend_by_code(bob.client.friend_code().unwrap())
        .await
        .unwrap();
    alice_is(FriendStatus::PendingReceived).await;

    // Bob forgets Alice's request and sends their own while Alice cannot answer.
    bob.client
        .reset_account("bob".to_owned(), "pass1234".to_owned())
        .await
        .unwrap();
    bob.client.connect().await.unwrap();
    alice.net.set_fault(Fault::HangBeforeServer);
    bob.client
        .add_friend_by_code(alice.client.friend_code().unwrap())
        .await
        .unwrap();
    assert!(
        eventually(async || {
            friend_status(&alice, &bob_uid).await == Some(FriendStatus::Accepted)
        })
        .await
    );
    alice_is(FriendStatus::PendingSent).await;

    alice.net.set_fault(Fault::None);
    alice_is(FriendStatus::Accepted).await;
    wait_until(|| *alice.logger.identity_changes.lock().unwrap() >= 1).await;

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

fn friend_identity(harness: &ClientHarness, user_id: &str) -> FriendIdentity {
    futures::executor::block_on(harness.client.get_friends())
        .unwrap()
        .into_iter()
        .find(|f| f.user_id == user_id)
        .expect("friend is listed")
        .identity
}

#[tokio::test]
async fn safety_numbers_verification_and_identity_change_after_peer_reset() {
    let server = FakeServerTransport::default();
    let alice = make_client(&server, "Alice", None);
    let bob = make_client(&server, "Bob", None);
    alice
        .client
        .register("alice".to_owned(), "pass123".to_owned())
        .await
        .unwrap();
    bob.client
        .register("bob".to_owned(), "pass456".to_owned())
        .await
        .unwrap();
    alice.client.connect().await.unwrap();
    bob.client.connect().await.unwrap();
    let alice_uid = alice.client.user_id().unwrap();
    let bob_uid = bob.client.user_id().unwrap();

    // Not a friend yet: no safety number, nothing to verify.
    assert!(matches!(
        alice.client.safety_number(bob_uid.clone()).await,
        Err(ObscuraError::InvalidArgument { .. })
    ));
    assert!(matches!(
        alice.client.mark_verified(bob_uid.clone()).await,
        Err(ObscuraError::InvalidArgument { .. })
    ));

    alice
        .client
        .add_friend_by_code(bob.client.friend_code().unwrap())
        .await
        .unwrap();
    wait_until(|| {
        futures::executor::block_on(bob.client.get_friends())
            .unwrap()
            .iter()
            .any(|f| f.user_id == alice_uid && f.status == FriendStatus::PendingReceived)
    })
    .await;
    bob.client.accept_friend(alice_uid.clone()).await.unwrap();
    wait_until(|| {
        futures::executor::block_on(alice.client.get_friends())
            .unwrap()
            .iter()
            .any(|f| f.user_id == bob_uid && f.status == FriendStatus::Accepted)
    })
    .await;

    // Symmetric: Alice's view of Bob is Bob's view of Alice.
    let alice_view = alice.client.safety_number(bob_uid.clone()).await.unwrap();
    let bob_view = bob.client.safety_number(alice_uid.clone()).await.unwrap();
    assert_eq!(alice_view.len(), 60);
    assert!(alice_view.bytes().all(|b| b.is_ascii_digit()));
    assert_eq!(alice_view, bob_view);

    // Trust on first use: a new friend is unverified and has no change to acknowledge.
    assert_eq!(friend_identity(&alice, &bob_uid), FriendIdentity::default());
    let friends_changes = || *alice.listener.friends_changes.lock().unwrap();
    let before = friends_changes();
    alice.client.mark_verified(bob_uid.clone()).await.unwrap();
    assert_eq!(
        friend_identity(&alice, &bob_uid).verification,
        IdentityVerification::Verified
    );
    wait_until(|| friends_changes() > before).await;
    // Verifying again changes nothing, so no event.
    let quiet = Duration::from_millis(100);
    tokio::time::sleep(quiet).await;
    let settled = friends_changes();
    alice.client.mark_verified(bob_uid.clone()).await.unwrap();
    tokio::time::sleep(quiet).await;
    assert_eq!(friends_changes(), settled);
    assert_eq!(*alice.listener.identity_changes.lock().unwrap(), 0);

    // Bob resets his account: same user id, new identity key.
    bob.client.wipe_device().await.unwrap();
    bob.client
        .reset_account("bob".to_owned(), "pass456".to_owned())
        .await
        .unwrap();
    bob.client.connect().await.unwrap();
    assert_eq!(bob.client.user_id().unwrap(), bob_uid);
    bob.client
        .add_friend_by_code(alice.client.friend_code().unwrap())
        .await
        .unwrap();

    wait_until(|| *alice.listener.identity_changes.lock().unwrap() == 1).await;
    assert_eq!(
        friend_identity(&alice, &bob_uid),
        FriendIdentity {
            verification: IdentityVerification::ChangedSinceVerified,
            unacknowledged_change: true,
        }
    );
    let alice_new_view = alice.client.safety_number(bob_uid.clone()).await.unwrap();
    assert_ne!(alice_new_view, alice_view);
    assert_eq!(
        alice_new_view,
        bob.client.safety_number(alice_uid.clone()).await.unwrap()
    );

    // Acknowledging clears the notice but not the broken verification.
    alice
        .client
        .acknowledge_identity_change(bob_uid.clone())
        .await
        .unwrap();
    assert_eq!(
        friend_identity(&alice, &bob_uid),
        FriendIdentity {
            verification: IdentityVerification::ChangedSinceVerified,
            unacknowledged_change: false,
        }
    );

    // Re-verifying binds to the new key; clearing returns to unverified.
    alice.client.mark_verified(bob_uid.clone()).await.unwrap();
    assert_eq!(
        friend_identity(&alice, &bob_uid).verification,
        IdentityVerification::Verified
    );
    alice.client.clear_verified(bob_uid.clone()).await.unwrap();
    assert_eq!(friend_identity(&alice, &bob_uid), FriendIdentity::default());

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn pix_attachments_encrypt_upload_download_and_cache() {
    let server = FakeServerTransport::default();
    let temp = tempfile::tempdir().unwrap();
    let alice_cache = temp
        .path()
        .join("alice_cache")
        .to_string_lossy()
        .into_owned();
    let bob_cache = temp.path().join("bob_cache").to_string_lossy().into_owned();
    let (alice, bob, _alice_uid, bob_uid) =
        setup_accepted_friends(&server, Some(alice_cache), Some(bob_cache)).await;

    // Capture upload & download_attachment_to_cache
    let capture_src = temp.path().join("photo.jpg");
    // SOI, an EXIF APP1 naming a place, one scan, EOI: the EXIF never leaves the device.
    std::fs::write(
        &capture_src,
        b"\xff\xd8\xff\xe1\x00\x0bExif\0\0GPS\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x12\x34\xff\xd9",
    )
    .unwrap();
    alice
        .client
        .send_capture(
            capture_src.to_string_lossy().into_owned(),
            MediaType::Photo,
            "Look at this".to_owned(),
            Some("{\"y\":0.5}".to_owned()),
            7,
            vec![bob_uid.clone()],
            true,
        )
        .await
        .unwrap();

    wait_until(|| {
        !futures::executor::block_on(bob.client.get_conversation_items())
            .unwrap()
            .is_empty()
            && !futures::executor::block_on(bob.client.get_stories())
                .unwrap()
                .is_empty()
    })
    .await;

    let bob_msgs = bob.client.get_conversation_items().await.unwrap();
    assert_eq!(bob_msgs.len(), 1);
    assert_eq!(
        bob_msgs[0].content,
        ConversationContent::Pix {
            media_type: MediaType::Photo,
            caption: Some("Look at this".to_owned()),
            caption_meta: Some("{\"y\":0.5}".to_owned()),
            display_duration: 7,
        }
    );

    let cached_path = bob
        .client
        .download_attachment_to_cache(bob_msgs[0].id)
        .await
        .unwrap();
    assert!(cached_path.ends_with(".jpg"));
    assert_eq!(
        std::fs::read(&cached_path).unwrap(),
        b"\xff\xd8\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x12\x34\xff\xd9"
    );

    // A photo that does not parse as JPEG is refused before anything is uploaded.
    let not_jpeg = temp.path().join("not_jpeg.jpg");
    std::fs::write(&not_jpeg, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").unwrap();
    let refused = alice
        .client
        .send_capture(
            not_jpeg.to_string_lossy().into_owned(),
            MediaType::Photo,
            String::new(),
            None,
            5,
            vec![bob_uid],
            true,
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), "INVALID_ARGUMENT");
    assert_eq!(server.state.lock().unwrap().attachments.len(), 1);

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn seen_receipts_mark_sender_message_viewed() {
    let server = FakeServerTransport::default();
    let (alice, bob, _alice_uid, bob_uid) = setup_accepted_friends(&server, None, None).await;

    alice
        .client
        .send_message(bob_uid, "Read me".to_owned())
        .await
        .unwrap();
    wait_until(|| {
        !futures::executor::block_on(bob.client.get_conversation_items())
            .unwrap()
            .is_empty()
    })
    .await;

    let bob_msgs = bob.client.get_conversation_items().await.unwrap();
    bob.client.mark_seen(bob_msgs[0].id).await.unwrap();
    wait_until(|| {
        futures::executor::block_on(alice.client.get_conversation_items())
            .unwrap()
            .first()
            .is_some_and(|m| m.viewed_at.is_some())
    })
    .await;

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn token_refresh_retries_401_handles_429_and_rejects_invalid_refresh() {
    let server = FakeServerTransport::default();
    let (alice, bob, _alice_uid, bob_uid) = setup_accepted_friends(&server, None, None).await;

    alice
        .client
        .send_message(bob_uid, "Before reset".to_owned())
        .await
        .unwrap();

    // 401 transparent token refresh + retry, and 429 Retry-After retry
    let alice_dev = alice.client.device_id().unwrap();
    server.invalidate_access_token(&alice_dev);
    server.push_override(
        "/v1/push-token",
        HttpResponse {
            status: 429,
            body: b"rate limited".to_vec(),
            retry_after: Some("0".to_owned()),
        },
    );
    alice
        .client
        .register_push_token("fcm_tok_1".to_owned())
        .await
        .unwrap();

    // Retry-After > 10s throws immediately without waiting
    server.push_override(
        "/v1/push-token",
        HttpResponse {
            status: 429,
            body: b"long wait".to_vec(),
            retry_after: Some("60".to_owned()),
        },
    );
    let rate_err = alice
        .client
        .register_push_token("fcm_tok_2".to_owned())
        .await
        .unwrap_err();
    assert!(matches!(rate_err, ObscuraError::Http { status: 429, .. }));

    // Malformed reset_account response preserves local data
    server.set_malformed_reset(true);
    assert!(
        alice
            .client
            .reset_account("alice".to_owned(), "pass123".to_owned())
            .await
            .is_err()
    );
    assert_eq!(alice.client.auth_state(), AuthState::Authenticated);
    assert!(
        !alice
            .client
            .get_conversation_items()
            .await
            .unwrap()
            .is_empty()
    );
    server.set_malformed_reset(false);

    // Rejected refresh signs out and transitions to LoggedOut
    server.set_reject_refresh(true);
    server.invalidate_access_token(&alice_dev);
    let auth_err = alice
        .client
        .register_push_token("fcm_tok_3".to_owned())
        .await
        .unwrap_err();
    assert_eq!(auth_err, ObscuraError::NotAuthenticated);
    assert_eq!(alice.client.auth_state(), AuthState::LoggedOut);

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn gateway_reconnect_and_push_drain_delivers_offline_messages() {
    let server = FakeServerTransport::default();
    let (alice, bob, _alice_uid, bob_uid) = setup_accepted_friends(&server, None, None).await;

    // Gateway text frame violation and server drop trigger reconnect
    let bob_dev = bob.client.device_id().unwrap();
    server.send_text_frame(&bob_dev, "unexpected text frame");
    wait_until(|| bob.client.connection_state() == ConnectionState::Reconnecting).await;
    bob.client.connect().await.unwrap();
    server.drop_websocket(&bob_dev);
    wait_until(|| bob.client.connection_state() == ConnectionState::Reconnecting).await;

    // process_pending_messages drains queued messages while offline
    bob.client.disconnect();
    alice
        .client
        .send_message(bob_uid, "While Bob offline".to_owned())
        .await
        .unwrap();
    let drained = bob.client.process_pending_messages(1_500).await.unwrap();
    assert!(drained >= 1);
    assert!(
        bob.client
            .get_conversation_items()
            .await
            .unwrap()
            .iter()
            .any(|m| {
                m.content
                    == ConversationContent::Message {
                        text: "While Bob offline".to_owned(),
                    }
            })
    );
    assert!(
        bob.listener
            .kinds_received
            .lock()
            .unwrap()
            .contains(&ContentKind::DirectMessage)
    );
    assert!(bob.storage.load().unwrap().is_some());

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

/// The debug log is user-visible and shareable, and logger lines reach the
/// system log: neither may name a user, device or envelope, even when the
/// failure text comes from libsignal or the host's transport.
#[tokio::test]
async fn receive_failures_never_log_user_device_or_envelope_ids() {
    let server = FakeServerTransport::default();
    let alice = make_client(&server, "Alice", None);
    let bob = make_client(&server, "Bob", None);
    alice
        .client
        .register("wren_quill".to_owned(), "pass123".to_owned())
        .await
        .unwrap();
    bob.client
        .register("osric_vale".to_owned(), "pass456".to_owned())
        .await
        .unwrap();
    alice.client.connect().await.unwrap();
    bob.client.connect().await.unwrap();
    let alice_uid = alice.client.user_id().unwrap();
    let alice_dev = alice.client.device_id().unwrap();
    let bob_uid = bob.client.user_id().unwrap();
    let bob_dev = bob.client.device_id().unwrap();

    alice
        .client
        .add_friend_by_code(bob.client.friend_code().unwrap())
        .await
        .unwrap();
    wait_until(|| {
        !futures::executor::block_on(bob.client.get_friends())
            .unwrap()
            .is_empty()
    })
    .await;
    bob.client.accept_friend(alice_uid.clone()).await.unwrap();
    wait_until(|| {
        futures::executor::block_on(alice.client.get_friends())
            .unwrap()
            .first()
            .is_some_and(|f| f.status == FriendStatus::Accepted)
    })
    .await;

    // Leave Bob's next message unacked in Alice's mailbox and replay it by hand.
    alice.client.disconnect();
    bob.client
        .send_message(alice_uid.clone(), "held for replay".to_owned())
        .await
        .unwrap();
    bob.delivery_pass().await;
    let envelope = server.state.lock().unwrap().devices[&alice_dev]
        .mailbox
        .last()
        .cloned()
        .expect("Bob's message waits in Alice's mailbox");
    let envelope_id = uuid_string(&envelope.id).unwrap();
    let stranger_uid = Uuid::new_v4().to_string();
    let unknown_dev = Uuid::new_v4().to_string();

    // Bob's device claimed by another user: the device directory rejects it.
    let mut claimed = envelope.clone();
    claimed.sender_user_id = uuid_to_bytes(&stranger_uid).unwrap();
    alice
        .client
        .receive_envelope_with_ack(claimed, |_| Ok(()))
        .await;

    // A device Alice has no session with: libsignal's error names its address.
    let mut sessionless = envelope.clone();
    sessionless.sender_device_id = uuid_to_bytes(&unknown_dev).unwrap();
    alice
        .client
        .receive_envelope_with_ack(sessionless, |_| Ok(()))
        .await;
    assert_eq!(alice.logger.decrypt_failures.lock().unwrap().len(), 2);

    // The real envelope decrypts, but the host's ack fails with text naming it.
    let ack_error = format!("socket closed before acking {envelope_id} for {alice_dev}");
    alice
        .client
        .receive_envelope_with_ack(envelope, |_| Err(ObscuraError::connection(ack_error)))
        .await;
    // An envelope still in flight at disconnect may also fail its ack.
    assert!(
        alice
            .logger
            .ack_failures
            .lock()
            .unwrap()
            .contains(&"socket closed before acking <id> for <id>".to_owned())
    );
    assert!(
        alice
            .client
            .get_conversation_items()
            .await
            .unwrap()
            .iter()
            .any(|m| {
                m.content
                    == ConversationContent::Message {
                        text: "held for replay".to_owned(),
                    }
            })
    );

    let debug_log = alice.client.get_debug_log();
    let logger_lines = alice.logger.lines.lock().unwrap().clone();
    for needle in ["RECV decrypt failed", "RECV ack failed"] {
        assert!(
            debug_log.iter().any(|l| l.contains(needle)),
            "{needle} missing from {debug_log:#?}"
        );
    }
    assert!(
        debug_log.iter().any(|l| l.contains("<id>")),
        "the libsignal and transport errors carry ids to redact: {debug_log:#?}"
    );
    let identifiers = [
        alice_uid.as_str(),
        alice_dev.as_str(),
        bob_uid.as_str(),
        bob_dev.as_str(),
        stranger_uid.as_str(),
        unknown_dev.as_str(),
        envelope_id.as_str(),
        "wren_quill",
        "osric_vale",
    ];
    for line in debug_log.iter().chain(&logger_lines) {
        for id in identifiers {
            assert!(!line.contains(id), "{line:?} names {id}");
        }
    }
    assert!(!logger_lines.is_empty());

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

fn spawn_drain(client: &Arc<ObscuraClient>) -> tokio::task::JoinHandle<PushDrainOutcome> {
    let client = Arc::clone(client);
    tokio::spawn(async move { client.drain_for_push(1_500).await })
}

#[tokio::test]
async fn background_disconnects_and_foreground_reconnects() {
    let server = FakeServerTransport::default();
    let alice = registered(&server, "Alice").await;
    assert_eq!(alice.client.connection_state(), ConnectionState::Connected);

    alice.client.app_backgrounded();
    assert_eq!(
        alice.client.connection_state(),
        ConnectionState::Disconnected
    );

    alice.client.app_foregrounded();
    wait_until(|| alice.client.connection_state() == ConnectionState::Connected).await;

    // Backgrounding while the foreground connect is still opening cancels it.
    alice.client.app_backgrounded();
    alice.client.app_foregrounded();
    alice.client.app_backgrounded();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        alice.client.connection_state(),
        ConnectionState::Disconnected
    );

    alice.client.shutdown().await;
}

#[tokio::test]
async fn restore_connects_only_when_foregrounded() {
    let server = FakeServerTransport::default();
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("alice.db").to_string_lossy().into_owned();
    let storage = Arc::new(MemorySessionStorage::default());

    let first = open_client(
        &server,
        "Alice",
        None,
        Arc::clone(&storage),
        Some(db.clone()),
        Arc::new(wall_clock_ms),
    );
    first
        .client
        .register("alice".to_owned(), "pass1234".to_owned())
        .await
        .unwrap();
    first.client.shutdown().await;
    drop(first);

    let background = open_client(
        &server,
        "Alice",
        None,
        Arc::clone(&storage),
        Some(db.clone()),
        Arc::new(wall_clock_ms),
    );
    background.client.app_backgrounded();
    assert!(background.client.restore_persisted_session().await);
    assert_eq!(
        background.client.connection_state(),
        ConnectionState::Disconnected
    );
    assert!(
        !background
            .listener
            .conn_states
            .lock()
            .unwrap()
            .contains(&ConnectionState::Connecting),
        "a backgrounded restore must never open the socket"
    );
    background.client.app_foregrounded();
    wait_until(|| background.client.connection_state() == ConnectionState::Connected).await;
    background.client.shutdown().await;
    drop(background);

    let foreground = open_client(
        &server,
        "Alice",
        None,
        storage,
        Some(db),
        Arc::new(wall_clock_ms),
    );
    assert!(foreground.client.restore_persisted_session().await);
    assert_eq!(
        foreground.client.connection_state(),
        ConnectionState::Connected
    );
    foreground.client.shutdown().await;
}

#[tokio::test]
async fn push_drain_holds_the_socket_and_releases_it_when_backgrounded() {
    let server = FakeServerTransport::default();
    let alice = registered(&server, "Alice").await;
    let bob = registered(&server, "Bob").await;
    befriend(&alice, &bob).await;
    let bob_uid = bob.client.user_id().unwrap();

    // Backgrounded and idle: a drain connects, delivers, then lets go.
    bob.client.app_backgrounded();
    alice
        .client
        .send_message(bob_uid.clone(), "while away".to_owned())
        .await
        .unwrap();
    alice.delivery_pass().await;
    let outcome = bob.client.drain_for_push(1_500).await;
    assert!(outcome.processed >= 1);
    assert_eq!(outcome.notice, Some(GenericNotice::NewMessage));
    assert_eq!(bob.client.connection_state(), ConnectionState::Disconnected);

    // Backgrounding mid-drain keeps the socket until the drain ends, and
    // what arrives meanwhile is noticed.
    bob.client.app_foregrounded();
    wait_until(|| bob.client.connection_state() == ConnectionState::Connected).await;
    let drain = spawn_drain(&bob.client);
    tokio::time::sleep(Duration::from_millis(50)).await;
    bob.client.app_backgrounded();
    assert_eq!(bob.client.connection_state(), ConnectionState::Connected);
    alice
        .client
        .send_message(bob_uid.clone(), "during drain".to_owned())
        .await
        .unwrap();
    let outcome = drain.await.unwrap();
    assert_eq!(outcome.notice, Some(GenericNotice::NewMessage));
    assert_eq!(bob.client.connection_state(), ConnectionState::Disconnected);

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn foregrounding_during_a_drain_stays_connected_without_a_notice() {
    let server = FakeServerTransport::default();
    let alice = registered(&server, "Alice").await;
    let bob = registered(&server, "Bob").await;
    befriend(&alice, &bob).await;
    let bob_uid = bob.client.user_id().unwrap();

    bob.client.app_backgrounded();
    alice
        .client
        .send_message(bob_uid, "queued".to_owned())
        .await
        .unwrap();
    let drain = spawn_drain(&bob.client);
    wait_until(|| bob.client.connection_state() == ConnectionState::Connected).await;
    bob.client.app_foregrounded();
    let outcome = drain.await.unwrap();
    assert!(outcome.processed >= 1);
    assert_eq!(outcome.notice, None, "the user is already in the app");
    assert_eq!(bob.client.connection_state(), ConnectionState::Connected);

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn drain_notice_ranks_pix_over_message_over_friend_request() {
    let server = FakeServerTransport::default();
    let temp = tempfile::tempdir().unwrap();
    let alice = registered(&server, "Alice").await;
    let bob = registered(&server, "Bob").await;
    let carol = registered(&server, "Carol").await;
    let dave = registered(&server, "Dave").await;
    befriend(&alice, &bob).await;
    let bob_uid = bob.client.user_id().unwrap();
    let bob_code = bob.client.friend_code().unwrap();

    bob.client.app_backgrounded();

    carol
        .client
        .add_friend_by_code(bob_code.clone())
        .await
        .unwrap();
    carol.delivery_pass().await;
    let outcome = bob.client.drain_for_push(1_500).await;
    assert_eq!(outcome.notice, Some(GenericNotice::NewFriendRequest));

    dave.client.add_friend_by_code(bob_code).await.unwrap();
    alice
        .client
        .send_message(bob_uid.clone(), "hi".to_owned())
        .await
        .unwrap();
    dave.delivery_pass().await;
    alice.delivery_pass().await;
    let outcome = bob.client.drain_for_push(1_500).await;
    assert_eq!(outcome.notice, Some(GenericNotice::NewMessage));

    let photo = temp.path().join("pix.jpg");
    // SOI, one scan, EOI: the smallest JPEG the metadata stripper accepts.
    std::fs::write(
        &photo,
        b"\xff\xd8\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x12\x34\xff\xd9",
    )
    .unwrap();
    alice
        .client
        .send_capture(
            photo.to_string_lossy().into_owned(),
            MediaType::Photo,
            String::new(),
            None,
            5,
            vec![bob_uid.clone()],
            false,
        )
        .await
        .unwrap();
    alice
        .client
        .send_message(bob_uid, "after the pix".to_owned())
        .await
        .unwrap();
    alice.delivery_pass().await;
    let outcome = bob.client.drain_for_push(1_500).await;
    assert_eq!(outcome.notice, Some(GenericNotice::NewPix));

    // Nothing new: nothing to post.
    let outcome = bob.client.drain_for_push(1_500).await;
    assert_eq!(outcome.notice, None);
    assert_eq!(bob.client.connection_state(), ConnectionState::Disconnected);

    for c in [alice, bob, carol, dave] {
        c.client.shutdown().await;
    }
}

#[tokio::test]
async fn attachment_that_expires_during_download_leaves_no_cached_file() {
    use std::sync::atomic::{AtomicI64, Ordering};

    let server = FakeServerTransport::default();
    let temp = tempfile::tempdir().unwrap();
    let bob_cache = temp.path().join("bob_cache");

    // Bob's clock runs at real time plus an offset the server can move.
    let offset = Arc::new(AtomicI64::new(0));
    let bob_offset = Arc::clone(&offset);
    let alice = make_client(&server, "Alice", None);
    let bob = make_client_with_clock(
        &server,
        "Bob",
        Some(bob_cache.to_string_lossy().into_owned()),
        Arc::new(move || wall_clock_ms() + bob_offset.load(Ordering::SeqCst)),
    );

    alice
        .client
        .register("alice".to_owned(), "pass123".to_owned())
        .await
        .unwrap();
    bob.client
        .register("bob".to_owned(), "pass456".to_owned())
        .await
        .unwrap();
    alice.client.connect().await.unwrap();
    bob.client.connect().await.unwrap();
    let alice_uid = alice.client.user_id().unwrap();
    let bob_uid = bob.client.user_id().unwrap();

    alice
        .client
        .add_friend_by_code(bob.client.friend_code().unwrap())
        .await
        .unwrap();
    wait_until(|| {
        !futures::executor::block_on(bob.client.get_friends())
            .unwrap()
            .is_empty()
    })
    .await;
    bob.client.accept_friend(alice_uid).await.unwrap();
    wait_until(|| {
        futures::executor::block_on(alice.client.get_friends())
            .unwrap()
            .first()
            .is_some_and(|f| f.status == FriendStatus::Accepted)
    })
    .await;

    let src = temp.path().join("photo.jpg");
    std::fs::write(
        &src,
        b"\xff\xd8\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x12\x34\xff\xd9",
    )
    .unwrap();
    alice
        .client
        .send_capture(
            src.to_string_lossy().into_owned(),
            MediaType::Photo,
            String::new(),
            None,
            5,
            vec![bob_uid],
            false,
        )
        .await
        .unwrap();
    wait_until(|| {
        !futures::executor::block_on(bob.client.get_conversation_items())
            .unwrap()
            .is_empty()
    })
    .await;
    let pix_id = bob.client.get_conversation_items().await.unwrap()[0].id;

    // While the server serves the download, Bob's clock passes the 30-day
    // limit, as if the sweep ran and purged this pix mid-download.
    let hook_offset = Arc::clone(&offset);
    server.state.lock().unwrap().on_attachment_get = Some(Arc::new(move || {
        hook_offset.store(31 * 24 * 60 * 60 * 1000, Ordering::SeqCst);
    }));

    let result = bob.client.download_attachment_to_cache(pix_id).await;
    assert!(
        result.is_err(),
        "an expired entry must not return a cached path"
    );
    let leftover: Vec<_> = std::fs::read_dir(&bob_cache)
        .map(|d| d.flatten().map(|e| e.file_name()).collect())
        .unwrap_or_default();
    assert!(
        leftover.is_empty(),
        "decrypted media left in the cache: {leftover:?}"
    );

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn sweep_retains_pending_media_purge_on_delete_failure_and_retries() {
    let server = FakeServerTransport::default();
    let temp = tempfile::tempdir().unwrap();
    let cache_dir = temp.path().join("cache");
    let alice = make_client(
        &server,
        "Alice",
        Some(cache_dir.to_string_lossy().into_owned()),
    );
    alice
        .client
        .register("alice".to_owned(), "pass123".to_owned())
        .await
        .unwrap();

    let src = temp.path().join("story.jpg");
    std::fs::write(
        &src,
        b"\xff\xd8\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x12\x34\xff\xd9",
    )
    .unwrap();

    for _ in 0..2 {
        alice
            .client
            .send_capture(
                src.to_string_lossy().into_owned(),
                MediaType::Photo,
                String::new(),
                None,
                5,
                vec![],
                true,
            )
            .await
            .unwrap();
    }

    let stories = alice.client.get_stories().await.unwrap();
    assert_eq!(stories.len(), 2);
    let first_path = std::path::PathBuf::from(
        alice
            .client
            .download_attachment_to_cache(stories[0].id)
            .await
            .unwrap(),
    );
    let second_path = std::path::PathBuf::from(
        alice
            .client
            .download_attachment_to_cache(stories[1].id)
            .await
            .unwrap(),
    );
    assert!(first_path.exists());
    assert!(second_path.exists());

    // Replace the first cached file with a directory so fs::remove_file fails
    // (even when running as root), simulating a transient filesystem error.
    std::fs::remove_file(&first_path).unwrap();
    std::fs::create_dir(&first_path).unwrap();

    let far_future = wall_clock_ms() + 31 * 24 * 60 * 60 * 1000;
    alice.client.sweep_expired_at(far_future).await.unwrap();

    // The second file must still be purged even though the first failed.
    assert!(
        !second_path.exists(),
        "sweep must continue purging remaining refs after one fails"
    );
    assert!(first_path.exists());

    // Clear the error condition by restoring a regular file at the first path.
    std::fs::remove_dir(&first_path).unwrap();
    std::fs::write(&first_path, b"retry-payload").unwrap();

    // The next sweep must retry the retained pending_media_purges entry.
    alice.client.sweep_expired_at(far_future + 1).await.unwrap();
    assert!(
        !first_path.exists(),
        "subsequent sweep must retry and delete the previously failed ref"
    );

    // Once purged, the pending marker is removed so a later sweep does not
    // touch a file at the same path.
    std::fs::write(&first_path, b"after-purge").unwrap();
    alice.client.sweep_expired_at(far_future + 2).await.unwrap();
    assert!(
        first_path.exists(),
        "pending_media_purges marker must be removed after a successful purge"
    );

    alice.client.shutdown().await;
}

#[tokio::test]
async fn peer_messages_set_silent_flag_by_payload() {
    let server = FakeServerTransport::default();
    let temp = tempfile::tempdir().unwrap();
    let alice = make_client(&server, "Alice", None);
    let bob = make_client(&server, "Bob", None);

    alice
        .client
        .register("alice".to_owned(), "pass123".to_owned())
        .await
        .unwrap();
    bob.client
        .register("bob".to_owned(), "pass456".to_owned())
        .await
        .unwrap();
    alice.client.connect().await.unwrap();
    bob.client.connect().await.unwrap();

    let alice_uid = alice.client.user_id().unwrap();
    let bob_uid = bob.client.user_id().unwrap();

    // One sender's only: the other phone syncs with its own account meanwhile.
    let take_requests = |sender: &str| {
        let mut requests = std::mem::take(&mut server.state.lock().unwrap().sent_requests);
        requests.retain(|r| r.sender_user_id == sender);
        requests
    };

    // 1. FriendRequest to Bob -> silent: false.
    take_requests(&alice_uid);
    alice
        .client
        .add_friend_by_code(bob.client.friend_code().unwrap())
        .await
        .unwrap();
    alice.delivery_pass().await;
    let reqs = take_requests(&alice_uid);
    assert!(
        reqs.iter()
            .any(|r| r.recipient_user_ids == vec![bob_uid.clone()] && !r.silent),
        "FriendRequest to peer must have silent=false"
    );

    wait_until(|| {
        !futures::executor::block_on(bob.client.get_friends())
            .unwrap()
            .is_empty()
    })
    .await;

    // 2. FriendAccept to Alice -> silent: true.
    take_requests(&alice_uid);
    bob.client.accept_friend(alice_uid.clone()).await.unwrap();
    bob.delivery_pass().await;
    let reqs = take_requests(&bob_uid);
    assert!(!reqs.is_empty());
    assert!(
        reqs.iter().all(|r| r.silent),
        "FriendAccept and its FriendListSync must have silent=true"
    );

    wait_until(|| {
        futures::executor::block_on(alice.client.get_friends())
            .unwrap()
            .first()
            .is_some_and(|f| f.status == FriendStatus::Accepted)
    })
    .await;

    // 3. DirectMessage -> silent: false.
    take_requests(&alice_uid);
    alice
        .client
        .send_message(bob_uid.clone(), "hello".to_owned())
        .await
        .unwrap();
    alice.delivery_pass().await;
    let reqs = take_requests(&alice_uid);
    let peer_reqs: Vec<_> = reqs
        .iter()
        .filter(|r| r.recipient_user_ids.contains(&bob_uid))
        .collect();
    assert!(!peer_reqs.is_empty());
    assert!(
        peer_reqs.iter().all(|r| !r.silent),
        "DirectMessage to peer must have silent=false"
    );

    wait_until(|| {
        !futures::executor::block_on(bob.client.get_conversation_items())
            .unwrap()
            .is_empty()
    })
    .await;

    // 4. Pix -> silent: false.
    let photo = temp.path().join("pix.jpg");
    std::fs::write(
        &photo,
        b"\xff\xd8\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x12\x34\xff\xd9",
    )
    .unwrap();
    take_requests(&alice_uid);
    alice
        .client
        .send_capture(
            photo.to_string_lossy().into_owned(),
            MediaType::Photo,
            String::new(),
            None,
            5,
            vec![bob_uid.clone()],
            false,
        )
        .await
        .unwrap();
    alice.delivery_pass().await;
    let reqs = take_requests(&alice_uid);
    let peer_reqs: Vec<_> = reqs
        .iter()
        .filter(|r| r.recipient_user_ids.contains(&bob_uid))
        .collect();
    assert!(!peer_reqs.is_empty());
    assert!(
        peer_reqs.iter().all(|r| !r.silent),
        "Pix to peer must have silent=false"
    );

    // 5. TypingSignal -> silent: true.
    take_requests(&alice_uid);
    alice
        .client
        .send_typing(bob_uid.clone(), obscura_core::TypingState::Started)
        .await
        .unwrap();
    alice.delivery_pass().await;
    let reqs = take_requests(&alice_uid);
    assert!(!reqs.is_empty());
    assert!(
        reqs.iter().all(|r| r.silent),
        "TypingSignal must have silent=true"
    );

    // 6. SeenReceipt -> silent: true.
    let dm_id = bob.client.get_conversation_items().await.unwrap()[0].id;
    take_requests(&alice_uid);
    bob.client.mark_seen(dm_id).await.unwrap();
    bob.delivery_pass().await;
    let reqs = take_requests(&bob_uid);
    assert!(!reqs.is_empty());
    assert!(
        reqs.iter().all(|r| r.silent),
        "SeenReceipt must have silent=true"
    );

    // 7. Story -> silent: true.
    take_requests(&alice_uid);
    alice
        .client
        .send_capture(
            photo.to_string_lossy().into_owned(),
            MediaType::Photo,
            "story".to_owned(),
            None,
            5,
            vec![],
            true,
        )
        .await
        .unwrap();
    alice.delivery_pass().await;
    let reqs = take_requests(&alice_uid);
    assert!(!reqs.is_empty());
    assert!(reqs.iter().all(|r| r.silent), "Story must have silent=true");

    // 8. Profile -> silent: true.
    take_requests(&alice_uid);
    alice
        .client
        .update_profile("Alice".to_owned(), "Bio".to_owned())
        .await
        .unwrap();
    alice.delivery_pass().await;
    let reqs = take_requests(&alice_uid);
    assert!(!reqs.is_empty());
    assert!(
        reqs.iter().all(|r| r.silent),
        "Profile update must have silent=true"
    );

    alice.client.shutdown().await;
    bob.client.shutdown().await;
}

#[tokio::test]
async fn self_sync_to_linked_device_is_always_silent() {
    let server = FakeServerTransport::default();
    let temp = tempfile::tempdir().unwrap();
    let alice = make_client(&server, "Alice", None);
    let bob = make_client(&server, "Bob", None);

    alice
        .client
        .register("alice".to_owned(), "pass123".to_owned())
        .await
        .unwrap();
    bob.client
        .register("bob".to_owned(), "pass456".to_owned())
        .await
        .unwrap();
    alice.client.connect().await.unwrap();
    bob.client.connect().await.unwrap();

    // Link a second device for Alice so self-sync actually delivers envelopes.
    let alice_ipad =
        link_secondary_device(&server, &alice, "alice", "pass123", "Alice iPad", None).await;

    let alice_uid = alice.client.user_id().unwrap();
    let bob_uid = bob.client.user_id().unwrap();

    // One sender's only: the other phone syncs with its own account meanwhile.
    let take_requests = |sender: &str| {
        let mut requests = std::mem::take(&mut server.state.lock().unwrap().sent_requests);
        requests.retain(|r| r.sender_user_id == sender);
        requests
    };

    // 1. FriendRequest -> FriendListSync self-sync has silent: true.
    take_requests(&alice_uid);
    alice
        .client
        .add_friend_by_code(bob.client.friend_code().unwrap())
        .await
        .unwrap();
    alice.delivery_pass().await;
    let reqs = take_requests(&alice_uid);
    assert!(
        reqs.iter()
            .filter(|r| r.recipient_user_ids == vec![alice_uid.clone()])
            .all(|r| r.silent),
        "FriendListSync self-sync must have silent=true"
    );

    wait_until(|| {
        !futures::executor::block_on(bob.client.get_friends())
            .unwrap()
            .is_empty()
    })
    .await;
    bob.client.accept_friend(alice_uid.clone()).await.unwrap();
    wait_until(|| {
        futures::executor::block_on(alice.client.get_friends())
            .unwrap()
            .first()
            .is_some_and(|f| f.status == FriendStatus::Accepted)
    })
    .await;

    // 2. DirectMessage -> peer request silent: false and excludes self; self-sync silent: true.
    take_requests(&alice_uid);
    alice
        .client
        .send_message(bob_uid.clone(), "hello".to_owned())
        .await
        .unwrap();
    alice.delivery_pass().await;
    let reqs = take_requests(&alice_uid);
    let peer_reqs: Vec<_> = reqs
        .iter()
        .filter(|r| r.recipient_user_ids.contains(&bob_uid))
        .collect();
    let self_reqs: Vec<_> = reqs
        .iter()
        .filter(|r| r.recipient_user_ids.contains(&alice_uid))
        .collect();
    assert!(!peer_reqs.is_empty());
    assert!(!self_reqs.is_empty());
    assert!(
        peer_reqs
            .iter()
            .all(|r| !r.silent && !r.recipient_user_ids.contains(&alice_uid)),
        "DirectMessage to peer must have silent=false and exclude self"
    );
    assert!(
        self_reqs.iter().all(|r| r.silent),
        "DirectMessage self-sync must have silent=true"
    );

    wait_until(|| {
        !futures::executor::block_on(bob.client.get_conversation_items())
            .unwrap()
            .is_empty()
            && !futures::executor::block_on(alice_ipad.client.get_conversation_items())
                .unwrap()
                .is_empty()
    })
    .await;

    // 3. Pix -> peer request silent: false and excludes self; self-sync silent: true.
    let photo = temp.path().join("pix.jpg");
    std::fs::write(
        &photo,
        b"\xff\xd8\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x12\x34\xff\xd9",
    )
    .unwrap();
    take_requests(&alice_uid);
    alice
        .client
        .send_capture(
            photo.to_string_lossy().into_owned(),
            MediaType::Photo,
            String::new(),
            None,
            5,
            vec![bob_uid.clone()],
            false,
        )
        .await
        .unwrap();
    alice.delivery_pass().await;
    let reqs = take_requests(&alice_uid);
    let peer_reqs: Vec<_> = reqs
        .iter()
        .filter(|r| r.recipient_user_ids.contains(&bob_uid))
        .collect();
    let self_reqs: Vec<_> = reqs
        .iter()
        .filter(|r| r.recipient_user_ids.contains(&alice_uid))
        .collect();
    assert!(!peer_reqs.is_empty());
    assert!(!self_reqs.is_empty());
    assert!(
        peer_reqs
            .iter()
            .all(|r| !r.silent && !r.recipient_user_ids.contains(&alice_uid)),
        "Pix to peer must have silent=false and exclude self"
    );
    assert!(
        self_reqs.iter().all(|r| r.silent),
        "Pix self-sync must have silent=true"
    );

    alice.client.shutdown().await;
    alice_ipad.client.shutdown().await;
    bob.client.shutdown().await;
}
