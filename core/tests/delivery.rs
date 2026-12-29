//! What an account commits reaches every device it is owed to, whatever interrupts it.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};

use obscura_core::error::ObscuraError;
use obscura_core::network::transport::{HttpResponse, SessionStorage as _};
use obscura_core::proto::client::{
    ClientMessage, FriendRequest, StoryPost, client_message::Payload,
};
use obscura_core::types::{
    AuthState, ConnectionState, ContentKind, ConversationContent, DeliveryStatus, FriendStatus,
    LoginScenario, MAX_EPHEMERAL_AGE_MS, MediaType, PushPlatform, STORY_MAX_AGE_MS, TypingState,
};
use obscura_core::{AccountStorageHost, SessionManager, SessionManagerConfig};
use uuid::Uuid;

use DeliveryStatus::{Failed, Sending, Sent};

use support::*;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Message,
    Pix,
    Story,
    Profile,
    Seen,
    Request,
    Accept,
    Remove,
}

const OPS: [Op; 8] = [
    Op::Message,
    Op::Pix,
    Op::Story,
    Op::Profile,
    Op::Seen,
    Op::Request,
    Op::Accept,
    Op::Remove,
];

const FAULTS: [Fault; 5] = [
    Fault::Offline,
    Fault::LoseResponse,
    Fault::HangBeforeServer,
    Fault::HangAfterServer,
    Fault::RefuseOwnDevices,
];

struct Cast {
    alice: ClientHarness,
    alice_tablet: ClientHarness,
    bob: ClientHarness,
}

async fn run(
    op: Op,
    alice: &ClientHarness,
    bob_uid: String,
    bob_code: String,
) -> Result<(), ObscuraError> {
    let client = &alice.client;
    match op {
        Op::Message => client
            .send_message(bob_uid, "hi".to_owned())
            .await
            .map(|_| ()),
        Op::Pix => capture(alice, vec![bob_uid], false).await,
        Op::Story => capture(alice, vec![], true).await,
        Op::Profile => {
            client
                .update_profile("Alice".to_owned(), "bio".to_owned())
                .await
        }
        Op::Seen => {
            let id = client.get_conversation_items().await?[0].id;
            client.mark_seen(id).await
        }
        Op::Request => client.add_friend_by_code(bob_code).await,
        Op::Accept => client.accept_friend(bob_uid).await,
        Op::Remove => client.remove_friend(bob_uid).await,
    }
}

async fn agrees(op: Op, cast: &Cast, alice_uid: &str, bob_uid: &str) -> bool {
    let everyone = [&cast.alice, &cast.alice_tablet, &cast.bob];
    let own_see = async |status: Option<FriendStatus>| {
        friend_status(&cast.alice, bob_uid).await == status
            && friend_status(&cast.alice_tablet, bob_uid).await == status
    };
    match op {
        Op::Message | Op::Pix | Op::Seen => {
            for who in everyone {
                let messages = who.client.get_conversation_items().await.unwrap();
                let [message] = &messages[..] else {
                    return false;
                };
                let is_pix = matches!(message.content, ConversationContent::Pix { .. });
                if is_pix != (op == Op::Pix) || message.viewed_at.is_some() != (op == Op::Seen) {
                    return false;
                }
            }
            true
        }
        Op::Story => {
            for who in everyone {
                if who.client.get_stories().await.unwrap().len() != 1 {
                    return false;
                }
            }
            true
        }
        Op::Profile => {
            for who in everyone {
                let profiles = who.client.get_profiles().await.unwrap();
                if !profiles
                    .iter()
                    .any(|p| p.user_id == alice_uid && p.display_name == "Alice")
                {
                    return false;
                }
            }
            true
        }
        Op::Request => {
            own_see(Some(FriendStatus::PendingSent)).await
                && friend_status(&cast.bob, alice_uid).await == Some(FriendStatus::PendingReceived)
        }
        Op::Accept => {
            own_see(Some(FriendStatus::Accepted)).await
                && friend_status(&cast.bob, alice_uid).await == Some(FriendStatus::Accepted)
        }
        Op::Remove => own_see(None).await,
    }
}

/// Runs `op` on Alice's phone under `fault`, kills the app, reopens it from disk on a healthy
/// network, and reports whether everyone agrees with nothing received twice.
async fn converges(op: Op, fault: Fault) -> bool {
    let server = FakeServerTransport::default();
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();

    let storage = Arc::new(MemorySessionStorage::default());
    let open_alice = || {
        open_client(
            &server,
            "Alice",
            None,
            Arc::clone(&storage),
            Some(path("alice.db")),
            Arc::new(wall_clock_ms),
        )
    };
    let alice = open_alice();
    alice
        .client
        .register("alice".to_owned(), "pass1234".to_owned())
        .await
        .unwrap();
    alice.client.connect().await.unwrap();
    let bob = registered(&server, "Bob").await;
    let alice_uid = alice.client.user_id().unwrap();
    let bob_uid = bob.client.user_id().unwrap();
    match op {
        Op::Request => {}
        Op::Accept => {
            bob.client
                .add_friend_by_code(alice.client.friend_code().unwrap())
                .await
                .unwrap();
            assert!(eventually(async || friend_status(&alice, &bob_uid).await.is_some()).await);
        }
        _ => befriend(&alice, &bob).await,
    }
    let alice_tablet =
        link_secondary_device(&server, &alice, "alice", "pass1234", "Tablet", None).await;
    if op == Op::Seen {
        bob.client
            .send_message(alice_uid.clone(), "hi".to_owned())
            .await
            .unwrap();
        for who in [&alice, &alice_tablet] {
            assert!(
                eventually(async || !who
                    .client
                    .get_conversation_items()
                    .await
                    .unwrap()
                    .is_empty())
                .await
            );
        }
    }

    alice.net.set_fault(fault);
    let bob_code = bob.client.friend_code().unwrap();
    run(op, &alice, bob_uid.clone(), bob_code).await.unwrap();
    assert!(
        eventually(async || alice.net.fault_hits() > 0).await,
        "{fault:?} never hit {op:?}"
    );
    alice.client.shutdown().await;
    drop(alice);

    let alice = open_alice();
    assert!(alice.client.restore_persisted_session().await);
    let cast = Cast {
        alice,
        alice_tablet,
        bob,
    };
    let mut ok = eventually(async || agrees(op, &cast, &alice_uid, &bob_uid).await).await;
    let kind = match op {
        Op::Message => Some(ContentKind::DirectMessage),
        Op::Pix => Some(ContentKind::Pix),
        Op::Story => Some(ContentKind::Story),
        _ => None,
    };
    if ok && let Some(kind) = kind {
        for who in [&cast.bob, &cast.alice_tablet] {
            wait_until(|| who.listener.kinds_received.lock().unwrap().contains(&kind)).await;
            let received = who.listener.kinds_received.lock().unwrap().clone();
            ok &= received.iter().filter(|m| **m == kind).count() == 1;
        }
    }
    for who in [&cast.alice, &cast.alice_tablet, &cast.bob] {
        who.client.shutdown().await;
    }
    ok
}

#[tokio::test(flavor = "multi_thread")]
async fn every_operation_converges_after_every_interruption() {
    let cells = OPS
        .into_iter()
        .flat_map(|op| FAULTS.map(|fault| (op, fault)))
        .map(async |(op, fault)| (!converges(op, fault).await).then_some((op, fault)));
    let diverged: Vec<_> = futures::future::join_all(cells)
        .await
        .into_iter()
        .flatten()
        .collect();
    assert!(diverged.is_empty(), "diverged: {diverged:#?}");
}

async fn messages(who: &ClientHarness) -> usize {
    who.client.get_conversation_items().await.unwrap().len()
}

async fn statuses(who: &ClientHarness) -> Vec<Option<DeliveryStatus>> {
    let messages = who.client.get_conversation_items().await.unwrap();
    messages.iter().map(|m| m.delivery).collect()
}

async fn send(from: &ClientHarness, to: &str) {
    from.client
        .send_message(to.to_owned(), "hi".to_owned())
        .await
        .unwrap();
}

async fn capture(
    from: &ClientHarness,
    peers: Vec<String>,
    to_story: bool,
) -> Result<(), ObscuraError> {
    let dir = tempfile::tempdir().unwrap();
    let photo = dir.path().join("photo.jpg");
    std::fs::write(&photo, JPEG).unwrap();
    from.client
        .send_capture(
            photo.to_string_lossy().into_owned(),
            MediaType::Photo,
            String::new(),
            None,
            5,
            peers,
            to_story,
        )
        .await
}

async fn shut_down(clients: &[&ClientHarness]) {
    for harness in clients {
        harness.client.shutdown().await;
    }
}

#[tokio::test]
async fn a_failed_first_connect_retries_until_it_is_disconnected_or_refused() {
    let server = FakeServerTransport::default();
    let (alice, bob, _, bob_uid) = setup_accepted_friends(&server, None, None).await;
    alice.client.disconnect();
    alice.net.set_fault(Fault::Offline);
    send(&alice, &bob_uid).await;
    assert_eq!(statuses(&alice).await, [Some(Sending)]);

    assert!(alice.client.connect().await.is_err());
    assert_eq!(
        alice.client.connection_state(),
        ConnectionState::Reconnecting
    );
    alice.net.set_fault(Fault::None);
    wait_until(|| alice.client.connection_state() == ConnectionState::Connected).await;
    assert!(eventually(async || messages(&bob).await == 1).await);

    alice.client.disconnect();
    alice.net.set_fault(Fault::Offline);
    assert!(alice.client.connect().await.is_err());
    alice.client.app_backgrounded();
    assert_eq!(
        alice.client.connection_state(),
        ConnectionState::Disconnected
    );

    alice.net.set_fault(Fault::None);
    server.set_reject_refresh(true);
    server.invalidate_access_token(&alice.client.device_id().unwrap());
    assert!(alice.client.connect().await.is_err());
    assert_eq!(alice.client.auth_state(), AuthState::LoggedOut);
    assert_eq!(
        alice.client.connection_state(),
        ConnectionState::Disconnected
    );
    shut_down(&[&alice, &bob]).await;
}

#[tokio::test]
async fn a_push_drain_in_the_background_leaves_nothing_reconnecting() {
    let server = FakeServerTransport::default();
    let alice = registered(&server, "Alice").await;
    alice.client.app_backgrounded();
    alice.net.set_fault(Fault::Offline);
    alice.client.drain_for_push(200).await;
    assert_eq!(
        alice.client.connection_state(),
        ConnectionState::Disconnected
    );
    shut_down(&[&alice]).await;
}

#[tokio::test]
async fn a_failed_send_is_retried_while_connected() {
    let server = FakeServerTransport::default();
    let (alice, bob, _, bob_uid) = setup_accepted_friends(&server, None, None).await;
    alice.delivery_pass().await;
    server.set_fail_send_messages(true);
    send(&alice, &bob_uid).await;
    alice.delivery_pass().await;
    assert_eq!(statuses(&alice).await, [Some(Sending)]);

    server.set_fail_send_messages(false);
    assert!(eventually(async || messages(&bob).await == 1).await);
    assert!(eventually(async || statuses(&alice).await == [Some(Sent)]).await);
    wait_until(|| !alice.listener.delivery_changes.lock().unwrap().is_empty()).await;
    assert_eq!(
        *alice.listener.delivery_changes.lock().unwrap(),
        [ContentKind::DirectMessage]
    );
    shut_down(&[&alice, &bob]).await;
}

#[tokio::test]
async fn an_entry_owed_only_to_own_devices_is_not_sending() {
    let server = FakeServerTransport::default();
    let (alice, bob, _, bob_uid) = setup_accepted_friends(&server, None, None).await;
    let tablet = link_secondary_device(&server, &alice, "alice", "pass123", "Tablet", None).await;
    alice.delivery_pass().await;
    alice.net.set_fault(Fault::RefuseOwnDevices);
    send(&alice, &bob_uid).await;
    assert!(eventually(async || statuses(&alice).await == [Some(Sent)]).await);
    assert_eq!(messages(&tablet).await, 0);

    alice.net.set_fault(Fault::None);
    assert!(eventually(async || messages(&tablet).await == 1).await);
    assert_eq!(alice.listener.delivery_changes.lock().unwrap().len(), 1);
    shut_down(&[&alice, &tablet, &bob]).await;
}

#[tokio::test]
async fn expired_entries_are_never_sent_but_their_receipts_are() {
    let server = FakeServerTransport::default();
    let now = Arc::new(AtomicI64::new(wall_clock_ms()));
    let clock = Arc::clone(&now);
    let alice = make_client_with_clock(
        &server,
        "Alice",
        None,
        Arc::new(move || clock.load(Ordering::SeqCst)),
    );
    alice
        .client
        .register("alice".to_owned(), "pass1234".to_owned())
        .await
        .unwrap();
    alice.client.connect().await.unwrap();
    let bob = registered(&server, "Bob").await;
    befriend(&alice, &bob).await;
    send(&bob, &alice.client.user_id().unwrap()).await;
    assert!(eventually(async || messages(&alice).await == 1).await);

    alice.delivery_pass().await;
    alice.client.disconnect();
    alice.net.set_fault(Fault::Offline);
    capture(&alice, vec![], true).await.unwrap();
    let received = alice.client.get_conversation_items().await.unwrap()[0].id;
    alice.client.mark_seen(received).await.unwrap();
    alice.delivery_pass().await;
    now.fetch_add(STORY_MAX_AGE_MS + 1, Ordering::SeqCst);
    alice.client.sweep_expired().await;
    assert_eq!(messages(&alice).await, 0);

    alice.net.set_fault(Fault::None);
    alice.client.connect().await.unwrap();
    assert!(
        eventually(
            async || bob.client.get_conversation_items().await.unwrap()[0]
                .viewed_at
                .is_some()
        )
        .await
    );
    alice.delivery_pass().await;
    assert!(bob.client.get_stories().await.unwrap().is_empty());

    alice.client.disconnect();
    alice.net.set_fault(Fault::Offline);
    send(&alice, &bob.client.user_id().unwrap()).await;
    alice.delivery_pass().await;
    now.fetch_add(MAX_EPHEMERAL_AGE_MS + 1, Ordering::SeqCst);
    alice.client.sweep_expired().await;
    alice.net.set_fault(Fault::None);
    alice.client.connect().await.unwrap();
    alice.delivery_pass().await;
    assert_eq!(alice.net.submissions(), 0);
    shut_down(&[&alice, &bob]).await;
}

#[tokio::test]
async fn a_removed_friend_is_owed_nothing() {
    let server = FakeServerTransport::default();
    let (alice, bob, alice_uid, bob_uid) = setup_accepted_friends(&server, None, None).await;
    alice.delivery_pass().await;
    alice.client.disconnect();
    alice.net.set_fault(Fault::Offline);
    send(&alice, &bob_uid).await;
    alice.client.remove_friend(bob_uid.clone()).await.unwrap();
    assert_eq!(messages(&alice).await, 0);
    alice.delivery_pass().await;

    alice.net.set_fault(Fault::None);
    server.state.lock().unwrap().sent_requests.clear();
    alice.client.connect().await.unwrap();
    alice.delivery_pass().await;
    let reached: Vec<String> = server
        .state
        .lock()
        .unwrap()
        .sent_requests
        .iter()
        .filter(|r| r.sender_user_id == alice_uid)
        .flat_map(|r| r.recipient_user_ids.clone())
        .collect();
    assert!(!reached.contains(&bob_uid));
    assert_eq!(messages(&bob).await, 0);

    let refused = alice
        .client
        .send_message(bob_uid.clone(), "hi".to_owned())
        .await
        .unwrap_err();
    assert_eq!(refused.code(), "INVALID_ARGUMENT");
    assert!(capture(&alice, vec![bob_uid], true).await.is_err());
    assert_eq!(messages(&alice).await, 0);
    assert!(alice.client.get_stories().await.unwrap().is_empty());
    shut_down(&[&alice, &bob]).await;
}

#[tokio::test]
async fn a_removed_friend_is_forgotten_and_heard_quietly_on_every_device() {
    let server = FakeServerTransport::default();
    let (alice, bob, alice_uid, bob_uid) = setup_accepted_friends(&server, None, None).await;
    let tablet = link_secondary_device(&server, &alice, "alice", "pass123", "Tablet", None).await;
    let devices = [&alice, &tablet];
    bob.client
        .update_profile("Bob".to_owned(), String::new())
        .await
        .unwrap();
    send(&bob, &alice_uid).await;
    capture(&bob, vec![], true).await.unwrap();
    let knows_bob = async |who: &ClientHarness| {
        let profiles = who.client.get_profiles().await.unwrap();
        profiles.iter().any(|p| p.user_id == bob_uid)
    };
    for who in devices {
        assert!(
            eventually(async || {
                messages(who).await == 1
                    && who.client.get_stories().await.unwrap().len() == 1
                    && knows_bob(who).await
            })
            .await
        );
    }

    alice.client.remove_friend(bob_uid.clone()).await.unwrap();
    for who in devices {
        assert!(eventually(async || friend_status(who, &bob_uid).await.is_none()).await);
        assert_eq!(messages(who).await, 0);
        assert!(who.client.get_stories().await.unwrap().is_empty());
        assert!(!knows_bob(who).await);
        wait_until(|| who.listener.kinds_erased.lock().unwrap().len() == 3).await;
        who.client.app_backgrounded();
        assert_eq!(who.client.connection_state(), ConnectionState::Disconnected);
    }

    send(&bob, &alice_uid).await;
    bob.delivery_pass().await;
    assert_eq!(statuses(&bob).await, [Some(Sent), Some(Sent)]);
    for who in devices {
        let outcome = who.client.drain_for_push(1_500).await;
        assert!(outcome.processed >= 1);
        assert_eq!(outcome.notice, None);
        assert_eq!(messages(who).await, 1, "kept for the case of adding them");
        assert!(who.logger.decrypt_failures.lock().unwrap().is_empty());
    }
    shut_down(&[&alice, &bob, &tablet]).await;
}

#[tokio::test]
async fn a_profile_replaced_while_it_is_sent_is_sent_again() {
    let server = FakeServerTransport::default();
    let (alice, bob, alice_uid, _) = setup_accepted_friends(&server, None, None).await;
    alice.delivery_pass().await;
    alice.net.set_fault(Fault::HangAfterServer);
    let rename = async |name: &str| {
        alice
            .client
            .update_profile(name.to_owned(), String::new())
            .await
            .unwrap();
    };
    rename("First").await;
    wait_until(|| alice.net.submissions() == 1).await;
    rename("Second").await;
    alice.net.set_fault(Fault::None);
    assert!(
        eventually(async || {
            let profiles = bob.client.get_profiles().await.unwrap();
            profiles
                .iter()
                .any(|p| p.user_id == alice_uid && p.display_name == "Second")
        })
        .await
    );
    shut_down(&[&alice, &bob]).await;
}

#[tokio::test]
async fn a_new_friend_receives_the_profile_written_before_them() {
    let server = FakeServerTransport::default();
    let alice = registered(&server, "Alice").await;
    let bob = registered(&server, "Bob").await;
    for who in [&alice, &bob] {
        who.client
            .update_profile("Name".to_owned(), String::new())
            .await
            .unwrap();
    }
    befriend(&alice, &bob).await;
    for who in [&alice, &bob] {
        assert!(eventually(async || who.client.get_profiles().await.unwrap().len() == 2).await);
    }
    shut_down(&[&alice, &bob]).await;
}

#[tokio::test]
async fn a_story_for_more_friends_than_one_request_holds_reaches_them_all() {
    const FRIENDS: usize = 101;
    let server = FakeServerTransport::default();
    let alice = registered(&server, "Alice").await;
    let bob = registered(&server, "Bob").await;
    alice.client.disconnect();
    alice.net.set_fault(Fault::Offline);

    let friends: Vec<String> = (0..FRIENDS).map(|_| Uuid::new_v4().to_string()).collect();
    for user_id in &friends {
        {
            // Every friend has a copy of Bob's device, which spares generating keys for each.
            let mut st = server.state.lock().unwrap();
            let original = &st.devices[&bob.client.device_id().unwrap()];
            let device_id = Uuid::new_v4().to_string();
            let copy = ServerDevice {
                device_id: device_id.clone(),
                user_id: user_id.clone(),
                name: String::new(),
                is_primary: true,
                registration_id: original.registration_id,
                identity_key: original.identity_key.clone(),
                signed_pre_key: original.signed_pre_key.clone(),
                last_resort_kyber_pre_key: original.last_resort_kyber_pre_key.clone(),
                one_time_pre_keys: Default::default(),
                kyber_pre_keys: Default::default(),
                token: String::new(),
                refresh_token: String::new(),
                expires_at: 0,
                mailbox: Vec::new(),
                ws_sink: None,
            };
            st.devices.insert(device_id, copy);
        }
        let request = ClientMessage {
            timestamp: 0,
            payload: Some(Payload::FriendRequest(FriendRequest {
                username: "friend".to_owned(),
            })),
        };
        let envelope_id = Uuid::new_v4().to_string();
        alice
            .client
            .route_message(request, user_id, &envelope_id, &envelope_id)
            .await
            .unwrap();
        alice.client.accept_friend(user_id.clone()).await.unwrap();
    }
    capture(&alice, vec![], true).await.unwrap();
    alice.net.set_fault(Fault::None);
    alice.client.connect().await.unwrap();
    alice
        .client
        .wait_for_delivery(Duration::from_secs(120))
        .await;
    let stories = alice.client.get_stories().await.unwrap();
    assert_eq!(
        stories[0].delivery,
        Some(Sent),
        "{:#?}",
        alice.client.get_debug_log()
    );

    {
        let st = server.state.lock().unwrap();
        for user_id in &friends {
            let device = st.devices.values().find(|d| &d.user_id == user_id).unwrap();
            assert_eq!(device.mailbox.len(), 2, "the acceptance and the story");
        }
    }
    shut_down(&[&alice, &bob]).await;
}

#[tokio::test]
async fn what_the_server_refuses_neither_spins_nor_blocks_the_rest() {
    let server = FakeServerTransport::default();
    let alice = registered(&server, "Alice").await;
    let bob = registered(&server, "Bob").await;
    let carol = registered(&server, "Carol").await;
    befriend(&alice, &bob).await;
    befriend(&alice, &carol).await;
    let (bob_uid, carol_uid) = (
        bob.client.user_id().unwrap(),
        carol.client.user_id().unwrap(),
    );
    shut_down(&[&carol]).await;
    alice.delivery_pass().await;
    remove_devices_of(&server, &carol_uid);

    send(&alice, &carol_uid).await;
    alice.delivery_pass().await;
    assert_eq!(statuses(&alice).await, [Some(Failed)]);
    let bad_request = HttpResponse {
        status: 400,
        body: Vec::new(),
        retry_after: None,
    };
    server.push_override("/v1/messages", bad_request);
    send(&alice, &bob_uid).await;
    alice.delivery_pass().await;
    assert_eq!(messages(&bob).await, 0);
    let requests = alice.net.requests();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(alice.net.requests(), requests);

    send(&alice, &bob_uid).await;
    assert!(eventually(async || messages(&bob).await == 2).await);
    alice.delivery_pass().await;
    assert_eq!(
        statuses(&alice).await,
        [Some(Failed), Some(Sent), Some(Sent)]
    );
    shut_down(&[&alice, &bob]).await;
}

#[tokio::test]
async fn a_refused_session_stops_delivery() {
    let server = FakeServerTransport::default();
    let (alice, bob, _, bob_uid) = setup_accepted_friends(&server, None, None).await;
    alice.delivery_pass().await;
    server.set_reject_refresh(true);
    server.invalidate_access_token(&alice.client.device_id().unwrap());
    send(&alice, &bob_uid).await;
    wait_until(|| alice.client.auth_state() == AuthState::LoggedOut).await;
    alice.delivery_pass().await;
    let requests = alice.net.requests();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(alice.net.requests(), requests);
    assert_eq!(statuses(&alice).await, [Some(Sending)]);
    shut_down(&[&alice, &bob]).await;
}

#[tokio::test]
async fn logout_stops_a_send_under_way_and_keeps_it_for_the_next_login() {
    let server = FakeServerTransport::default();
    let (alice, bob, _, bob_uid) = setup_accepted_friends(&server, None, None).await;
    alice.delivery_pass().await;
    alice.net.set_fault(Fault::HangBeforeServer);
    send(&alice, &bob_uid).await;
    wait_until(|| alice.net.submissions() == 1).await;
    alice.client.logout().await.unwrap();
    alice.net.set_fault(Fault::None);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(alice.net.submissions(), 0);
    assert_eq!(messages(&bob).await, 0);

    let login = alice
        .client
        .login("alice".to_owned(), "pass123".to_owned())
        .await
        .unwrap();
    assert_eq!(login, LoginScenario::ExistingDevice);
    alice.client.connect().await.unwrap();
    assert!(eventually(async || messages(&bob).await == 1).await);
    shut_down(&[&alice, &bob]).await;
}

#[tokio::test]
async fn a_linked_device_connects_even_when_its_history_does_not_restore() {
    let server = FakeServerTransport::default();
    let (alice, bob, _, bob_uid) = setup_accepted_friends(&server, None, None).await;
    send(&alice, &bob_uid).await;
    let tablet = make_client(&server, "Tablet", None);
    let request = tablet
        .client
        .begin_link(
            "alice".to_owned(),
            "pass123".to_owned(),
            "Tablet".to_owned(),
        )
        .await
        .unwrap();
    alice.client.approve_link(request.code()).await.unwrap();
    server.state.lock().unwrap().attachments.clear();

    assert!(tablet.client.complete_link(request).await.is_err());
    assert_eq!(tablet.client.auth_state(), AuthState::Authenticated);
    assert_eq!(tablet.client.connection_state(), ConnectionState::Connected);
    shut_down(&[&alice, &bob, &tablet]).await;
}

struct SingleAccountHost(String);

impl AccountStorageHost for SingleAccountHost {
    fn database_path(&self, _: String) -> Result<String, ObscuraError> {
        Ok(self.0.clone())
    }
    fn database_key(&self, _: String) -> Result<Vec<u8>, ObscuraError> {
        Ok(vec![7; 32])
    }
    fn discard_account_storage(&self, _: String) {}
    fn stored_accounts(&self) -> Vec<String> {
        Vec::new()
    }
    fn on_database_opened(&self, _: String) {}
}

#[tokio::test]
async fn suspending_lets_a_send_under_way_finish_but_never_waits_offline() {
    let server = FakeServerTransport::default();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("alice.db").to_string_lossy().into_owned();
    let storage = Arc::new(MemorySessionStorage::default());
    let alice = open_client(
        &server,
        "Alice",
        None,
        Arc::clone(&storage),
        Some(path.clone()),
        Arc::new(wall_clock_ms),
    );
    alice
        .client
        .register("alice".to_owned(), "pass1234".to_owned())
        .await
        .unwrap();
    alice.client.connect().await.unwrap();
    let bob = registered(&server, "Bob").await;
    befriend(&alice, &bob).await;
    let bob_uid = bob.client.user_id().unwrap();
    alice.client.shutdown().await;
    assert!(storage.load().unwrap().is_some());

    let net = server.new_link();
    let manager = SessionManager::new(
        SessionManagerConfig {
            api_url: "https://obscura.test".to_owned(),
            device_name: "Alice".to_owned(),
            attachment_cache_dir: None,
            push_platform: PushPlatform::Apns,
        },
        Arc::new(SingleAccountHost(path)),
        storage,
        Arc::new(net.clone()),
        Arc::new(TestLogger::default()),
        Arc::new(TestListener::default()),
        None,
        true,
    );
    // Less than suspending allows a send under way, so neither case may use all of it.
    let limit = Duration::from_secs(4);
    for fault in [Fault::HangBeforeServer, Fault::Offline] {
        manager.app_foregrounded();
        manager.start_restore();
        let client = manager.ready_client().await.unwrap();
        wait_until(|| client.connection_state() == ConnectionState::Connected).await;
        client.wait_for_delivery(Duration::from_secs(5)).await;
        net.set_fault(fault);
        client
            .send_message(bob_uid.clone(), "bye".to_owned())
            .await
            .unwrap();
        manager.app_backgrounded();
        let healing = net.clone();
        let heal = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            if fault == Fault::HangBeforeServer {
                healing.set_fault(Fault::None);
            }
        });
        let started = Instant::now();
        manager.suspend_client().await;
        assert!(started.elapsed() < limit);
        assert!(manager.current_client().is_none());
        assert!(eventually(async || messages(&bob).await == 1).await);
        heal.await.unwrap();
    }
    shut_down(&[&bob]).await;
}

#[tokio::test]
async fn a_device_reports_only_on_what_it_sent_itself() {
    let server = FakeServerTransport::default();
    let (alice, bob, _, bob_uid) = setup_accepted_friends(&server, None, None).await;
    let tablet = link_secondary_device(&server, &alice, "alice", "pass123", "Tablet", None).await;
    alice.delivery_pass().await;
    shut_down(&[&bob]).await;
    remove_devices_of(&server, &bob_uid);
    send(&alice, &bob_uid).await;
    assert!(eventually(async || messages(&tablet).await == 1).await);
    alice.delivery_pass().await;
    assert_eq!(statuses(&alice).await, [Some(Failed)]);
    assert_eq!(statuses(&tablet).await, [None]);
    shut_down(&[&alice, &tablet]).await;
}

#[tokio::test]
async fn friendships_and_profiles_never_expire_unsent() {
    let server = FakeServerTransport::default();
    let alice = registered(&server, "Alice").await;
    let bob = registered(&server, "Bob").await;
    let carol = registered(&server, "Carol").await;
    let [alice_uid, bob_uid, carol_uid] =
        [&alice, &bob, &carol].map(|who| who.client.user_id().unwrap());
    bob.client
        .add_friend_by_code(alice.client.friend_code().unwrap())
        .await
        .unwrap();
    assert!(eventually(async || friend_status(&alice, &bob_uid).await.is_some()).await);
    alice.delivery_pass().await;
    alice.client.disconnect();
    alice.net.set_fault(Fault::Offline);
    alice
        .client
        .update_profile("Alice".to_owned(), String::new())
        .await
        .unwrap();
    alice.client.accept_friend(bob_uid).await.unwrap();
    alice
        .client
        .add_friend_by_code(carol.client.friend_code().unwrap())
        .await
        .unwrap();
    alice.delivery_pass().await;
    let next_year = wall_clock_ms() + 12 * MAX_EPHEMERAL_AGE_MS;
    alice.client.sweep_expired_at(next_year).await.unwrap();

    alice.net.set_fault(Fault::None);
    alice.client.connect().await.unwrap();
    assert!(
        eventually(async || {
            friend_status(&bob, &alice_uid).await == Some(FriendStatus::Accepted)
                && friend_status(&carol, &alice_uid).await == Some(FriendStatus::PendingReceived)
                && !bob.client.get_profiles().await.unwrap().is_empty()
        })
        .await
    );
    assert_eq!(
        friend_status(&alice, &carol_uid).await,
        Some(FriendStatus::PendingSent)
    );
    shut_down(&[&alice, &bob, &carol]).await;
}

#[tokio::test]
async fn nobody_can_suppress_a_story_by_using_its_id_first() {
    let server = FakeServerTransport::default();
    let (alice, bob, _, bob_uid) = setup_accepted_friends(&server, None, None).await;
    let receive = async |sender: &str, timestamp: i64| {
        let story = ClientMessage {
            timestamp: timestamp as u64,
            payload: Some(Payload::Story(StoryPost {
                id: "story_1".to_owned(),
                content: "hi".to_owned(),
                ..Default::default()
            })),
        };
        let [device_id, envelope_id] = [(); 2].map(|()| Uuid::new_v4().to_string());
        alice
            .client
            .route_message(story, sender, &device_id, &envelope_id)
            .await
            .unwrap();
    };
    let [live, erased] = [(); 2].map(|()| Uuid::new_v4().to_string());
    receive(&erased, 1_000).await;
    alice.client.sweep_expired().await;
    for sender in [&erased, &live, &bob_uid, &bob_uid] {
        receive(sender, wall_clock_ms()).await;
    }
    let stories = alice.client.get_stories().await.unwrap();
    let mut authors: Vec<_> = stories.iter().map(|s| &s.author_user_id).collect();
    authors.sort();
    let mut expected = [&live, &bob_uid];
    expected.sort();
    assert_eq!(authors, expected);
    shut_down(&[&alice, &bob]).await;
}

#[tokio::test]
async fn a_capture_taken_offline_is_viewable_at_once_and_uploaded_once() {
    let server = FakeServerTransport::default();
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache").to_string_lossy().into_owned();
    let (alice, bob, _, bob_uid) = setup_accepted_friends(&server, Some(cache), None).await;
    alice.delivery_pass().await;
    alice.client.disconnect();
    alice.net.set_fault(Fault::Offline);
    capture(&alice, vec![bob_uid], true).await.unwrap();
    alice.delivery_pass().await;
    assert_eq!(statuses(&alice).await, [Some(Sending)]);
    let story = alice.client.get_stories().await.unwrap()[0].id;
    let shown = alice.client.download_attachment_to_cache(story).await;
    assert_eq!(std::fs::read(shown.unwrap()).unwrap(), JPEG);

    alice.net.set_fault(Fault::None);
    alice.client.connect().await.unwrap();
    assert!(
        eventually(async || {
            messages(&bob).await == 1 && bob.client.get_stories().await.unwrap().len() == 1
        })
        .await
    );
    alice.delivery_pass().await;
    assert_eq!(statuses(&alice).await, [Some(Sent)]);
    assert_eq!(server.state.lock().unwrap().attachments.len(), 1);
    shut_down(&[&alice, &bob]).await;
}

#[tokio::test]
async fn a_stuck_upload_holds_up_neither_messages_nor_logout() {
    let server = FakeServerTransport::default();
    let (alice, bob, _, bob_uid) = setup_accepted_friends(&server, None, None).await;
    alice.delivery_pass().await;
    alice.net.set_fault(Fault::HangUploads);
    capture(&alice, vec![bob_uid.clone()], false).await.unwrap();
    wait_until(|| alice.net.fault_hits() > 0).await;
    send(&alice, &bob_uid).await;
    assert!(eventually(async || messages(&bob).await == 1).await);
    let logout = tokio::time::timeout(Duration::from_secs(5), alice.client.logout());
    logout.await.expect("logout waits for the upload").unwrap();
    shut_down(&[&alice, &bob]).await;
}

#[tokio::test]
async fn a_refused_upload_fails_its_pix_until_it_is_accepted() {
    let server = FakeServerTransport::default();
    let (alice, bob, _, bob_uid) = setup_accepted_friends(&server, None, None).await;
    alice.delivery_pass().await;
    let too_large = HttpResponse {
        status: 413,
        body: Vec::new(),
        retry_after: None,
    };
    server.push_override("/v1/attachments", too_large);
    capture(&alice, vec![bob_uid], false).await.unwrap();
    alice.delivery_pass().await;
    assert_eq!(statuses(&alice).await, [Some(Failed)]);
    wait_until(|| *alice.listener.delivery_changes.lock().unwrap() == [ContentKind::Pix]).await;

    alice.client.disconnect();
    alice.client.connect().await.unwrap();
    assert!(eventually(async || messages(&bob).await == 1).await);
    alice.delivery_pass().await;
    assert_eq!(statuses(&alice).await, [Some(Sent)]);
    shut_down(&[&alice, &bob]).await;
}

#[tokio::test]
async fn a_device_linked_before_an_upload_still_gets_the_pix() {
    let server = FakeServerTransport::default();
    let (alice, bob, _, bob_uid) = setup_accepted_friends(&server, None, None).await;
    alice.delivery_pass().await;
    let too_large = HttpResponse {
        status: 413,
        body: Vec::new(),
        retry_after: None,
    };
    server.push_override("/v1/attachments", too_large);
    capture(&alice, vec![bob_uid], false).await.unwrap();
    alice.delivery_pass().await;
    let tablet = link_secondary_device(&server, &alice, "alice", "pass123", "Tablet", None).await;
    assert_eq!(messages(&tablet).await, 0);

    alice.client.disconnect();
    alice.client.connect().await.unwrap();
    assert!(eventually(async || messages(&tablet).await == 1).await);
    shut_down(&[&alice, &bob, &tablet]).await;
}

#[tokio::test]
async fn a_push_token_is_registered_once_the_server_can_be_reached() {
    let server = FakeServerTransport::default();
    let alice = registered(&server, "Alice").await;
    alice.client.disconnect();
    alice.net.set_fault(Fault::Offline);
    for token in ["old", "new"] {
        alice
            .client
            .register_push_token(token.to_owned())
            .await
            .unwrap();
    }
    alice.delivery_pass().await;
    alice.net.set_fault(Fault::None);
    alice.client.connect().await.unwrap();
    alice.delivery_pass().await;
    assert_eq!(server.state.lock().unwrap().push_tokens, ["new"]);
    shut_down(&[&alice]).await;
}

#[tokio::test]
async fn a_stuck_typing_signal_holds_up_no_messages() {
    let server = FakeServerTransport::default();
    let (alice, bob, _, bob_uid) = setup_accepted_friends(&server, None, None).await;
    alice.delivery_pass().await;
    alice.net.set_fault(Fault::HangBeforeServer);
    let client = Arc::clone(&alice.client);
    let typing_to = bob_uid.clone();
    let typing =
        tokio::spawn(async move { client.send_typing(typing_to, TypingState::Started).await });
    wait_until(|| alice.net.submissions() == 1).await;
    send(&alice, &bob_uid).await;
    wait_until(|| alice.net.submissions() == 2).await;
    alice.net.set_fault(Fault::None);
    typing.await.unwrap().unwrap();
    assert!(eventually(async || messages(&bob).await == 1).await);
    shut_down(&[&alice, &bob]).await;
}

#[tokio::test]
async fn a_stuck_prekey_sync_holds_up_neither_receiving_nor_logout() {
    let server = FakeServerTransport::default();
    let bob = registered(&server, "Bob").await;
    let alice = registered(&server, "Alice").await;
    alice.net.set_fault(Fault::HangPrekeySync);
    // The first message of a session uses up a prekey, which is what starts a sync.
    befriend(&bob, &alice).await;
    wait_until(|| alice.net.fault_hits() > 0).await;
    send(&bob, &alice.client.user_id().unwrap()).await;
    assert!(eventually(async || messages(&alice).await == 1).await);
    let logout = tokio::time::timeout(Duration::from_secs(5), alice.client.logout());
    logout.await.expect("logout waits for the sync").unwrap();
    shut_down(&[&alice, &bob]).await;
}
