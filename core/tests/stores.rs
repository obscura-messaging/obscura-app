use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use futures::executor::block_on;
use libsignal_protocol::{
    CiphertextMessage, GenericSignedPreKey, IdentityKeyPair, PreKeyBundle, PreKeySignalMessage,
    message_decrypt, message_encrypt, process_prekey_bundle,
};
use obscura_core::crypto::{attachment, prekeys};
use obscura_core::entry::{Entry, EntryBody};
use obscura_core::error::ObscuraError;
use obscura_core::store::signal_store::{
    ARCHIVE_AGE_MS, MIN_ONE_TIME_KEPT, STALE_ONE_TIME_AGE_MS, SignalStore, address_for,
};
use obscura_core::store::{
    DbHandle, PostCommitEffect, content_store,
    device_store::{self, LocalDevice},
    friend_store::{self, FriendList},
    history_sync, identity_store,
    outbox::{self, Fact, Lane, Outcome, Outgoing, Owed},
};
use obscura_core::types::{
    ClientEvent, DeliveryStatus, Friend, FriendIdentity, FriendStatus, IdentityVerification,
    MAX_EPHEMERAL_AGE_MS, MediaType, ProfileItem, STORY_MAX_AGE_MS, StoredAttachment,
};

#[tokio::test]
async fn sqlcipher_key_verification_legacy_cutover_and_open_path_registry() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("obscura_test.db");
    let db_path_str = db_path.to_str().unwrap();
    let key_a = [0x11u8; 32];
    let key_b = [0x22u8; 32];

    // Invalid key length rejected
    assert!(matches!(
        DbHandle::open(Some(db_path_str), &[1, 2, 3], None),
        Err(ObscuraError::InvalidArgument { .. })
    ));

    let db = DbHandle::open(Some(db_path_str), &key_a, None).unwrap();

    // Concurrent open on the same path is forbidden while open
    assert!(matches!(
        DbHandle::open(Some(db_path_str), &key_a, None),
        Err(ObscuraError::InvalidArgument { .. })
    ));

    db.shutdown().await;

    // Wrong key returns DatabaseUndecryptable, and unregisters the path so a retry works!
    assert!(matches!(
        DbHandle::open(Some(db_path_str), &key_b, None),
        Err(ObscuraError::DatabaseUndecryptable { .. })
    ));

    // Reopening with the right key works immediately after failed open
    let db2 = DbHandle::open(Some(db_path_str), &key_a, None).unwrap();
    // Simulate a legacy pre-Rust database (user_version = 0 with existing tables)
    db2.write_tx(|ctx| {
        ctx.conn.execute_batch("PRAGMA user_version = 0;")?;
        Ok(())
    })
    .await
    .unwrap();
    db2.shutdown().await;

    assert!(matches!(
        DbHandle::open(Some(db_path_str), &key_a, None),
        Err(ObscuraError::DatabaseUndecryptable { .. })
    ));
}

#[tokio::test]
async fn pqxdh_session_kyber_one_time_vs_last_resort_replay_and_identity_cascade() {
    let effects: Arc<Mutex<Vec<PostCommitEffect>>> = Arc::new(Mutex::new(Vec::new()));
    let eff_clone = Arc::clone(&effects);
    let alice_db = DbHandle::open(
        None,
        &[],
        Some(Arc::new(move |eff| {
            eff_clone.lock().unwrap().push(eff);
        })),
    )
    .unwrap();
    let bob_db = DbHandle::open(None, &[], None).unwrap();

    let alice_uid = "11111111-1111-4111-8111-111111111111";
    let alice_dev = "11111111-1111-4111-8111-1111111111d1";
    let bob_uid = "22222222-2222-4222-8222-222222222222";
    let bob_dev1 = "22222222-2222-4222-8222-2222222222d1";
    let bob_dev2 = "22222222-2222-4222-8222-2222222222d2";

    let alice_keys =
        prekeys::generate_provisioning_keys(IdentityKeyPair::generate(&mut rand::rng()), 1_000)
            .await
            .unwrap();
    let bob_identity = IdentityKeyPair::generate(&mut rand::rng());
    let bob_keys = prekeys::generate_provisioning_keys(bob_identity, 1_000)
        .await
        .unwrap();

    alice_db
        .write_tx(move |ctx| {
            prekeys::install(ctx.conn, &alice_keys)?;
            device_store::store_local(
                ctx.conn,
                alice_uid,
                &device_store::LocalDevice {
                    device_id: alice_dev.to_owned(),
                    primary_device_id: alice_dev.to_owned(),
                },
            )
        })
        .await
        .unwrap();

    let bob_keys_clone = bob_keys.clone();
    bob_db
        .write_tx(move |ctx| {
            prekeys::install(ctx.conn, &bob_keys_clone)?;
            device_store::store_local(
                ctx.conn,
                bob_uid,
                &device_store::LocalDevice {
                    device_id: bob_dev1.to_owned(),
                    primary_device_id: bob_dev1.to_owned(),
                },
            )
        })
        .await
        .unwrap();

    // Test 1: Session using last-resort Kyber prekey rejects replayed base key
    let bundle_last_resort = PreKeyBundle::new(
        bob_keys.registration_id,
        libsignal_protocol::DeviceId::new(1).unwrap(),
        None,
        bob_keys.signed_pre_key.id().unwrap(),
        bob_keys.signed_pre_key.public_key().unwrap(),
        bob_keys.signed_pre_key.signature().unwrap(),
        bob_keys.last_resort_kyber_pre_key.id().unwrap(),
        bob_keys.last_resort_kyber_pre_key.public_key().unwrap(),
        bob_keys.last_resort_kyber_pre_key.signature().unwrap(),
        *bob_keys.identity.identity_key(),
    )
    .unwrap();

    let first_ciphertext: Vec<u8> = alice_db
        .write_tx(move |ctx| {
            device_store::add(ctx.conn, bob_uid, bob_dev1)?;
            device_store::add(ctx.conn, bob_uid, bob_dev2)?;
            let remote = address_for(bob_dev1);
            let local = address_for(alice_dev);
            let mut s = ctx.signal_store();
            let mut i = ctx.signal_store();
            block_on(process_prekey_bundle(
                &remote,
                &local,
                &mut s,
                &mut i,
                &bundle_last_resort,
                SystemTime::now(),
                &mut rand::rng(),
            ))
            .unwrap();
            let ct = block_on(message_encrypt(
                b"hello bob",
                &remote,
                &local,
                &mut s,
                &mut i,
                SystemTime::now(),
                &mut rand::rng(),
            ))
            .unwrap();
            match ct {
                CiphertextMessage::PreKeySignalMessage(m) => Ok(m.serialized().to_vec()),
                _ => panic!("expected PreKeySignalMessage"),
            }
        })
        .await
        .unwrap();

    // Bob decrypts once -> succeeds, last-resort key stays in DB
    let ct_clone = first_ciphertext.clone();
    let pt = bob_db
        .write_tx(move |ctx| {
            device_store::add(ctx.conn, alice_uid, alice_dev)?;
            let pk_msg = PreKeySignalMessage::try_from(&ct_clone[..]).unwrap();
            let mut s = ctx.signal_store();
            let mut i = ctx.signal_store();
            let mut p = ctx.signal_store();
            let sp = ctx.signal_store();
            let mut kp = ctx.signal_store();
            Ok(block_on(message_decrypt(
                &CiphertextMessage::PreKeySignalMessage(pk_msg),
                &address_for(alice_dev),
                &address_for(bob_dev1),
                &mut s,
                &mut i,
                &mut p,
                &sp,
                &mut kp,
                &mut rand::rng(),
            ))
            .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(pt, b"hello bob");

    // Replaying the same PreKeySignalMessage after deleting Bob's session is rejected because (kyber_id, signed_id, base_key) was recorded!
    let ct_replay = first_ciphertext.clone();
    let replay_failed = bob_db
        .write_tx(move |ctx| {
            ctx.conn.execute("DELETE FROM signal_sessions", []).unwrap();
            let pk_msg = PreKeySignalMessage::try_from(&ct_replay[..]).unwrap();
            let mut s = ctx.signal_store();
            let mut i = ctx.signal_store();
            let mut p = ctx.signal_store();
            let sp = ctx.signal_store();
            let mut kp = ctx.signal_store();
            let res = block_on(message_decrypt(
                &CiphertextMessage::PreKeySignalMessage(pk_msg),
                &address_for(alice_dev),
                &address_for(bob_dev1),
                &mut s,
                &mut i,
                &mut p,
                &sp,
                &mut kp,
                &mut rand::rng(),
            ));
            Ok(res.is_err())
        })
        .await
        .unwrap();
    assert!(
        replay_failed,
        "reused base key with last-resort Kyber prekey must fail"
    );

    // Alice verifies Bob's first identity key.
    alice_db
        .write_tx(move |ctx| {
            assert_eq!(
                identity_store::friend_identity(ctx.conn, bob_uid)?,
                FriendIdentity::default()
            );
            assert!(identity_store::mark_verified(ctx.conn, bob_uid)?);
            assert!(!identity_store::mark_verified(ctx.conn, bob_uid)?);
            assert_eq!(
                identity_store::friend_identity(ctx.conn, bob_uid)?.verification,
                IdentityVerification::Verified
            );
            // No identity key is known for a user Alice never had a session with.
            assert!(matches!(
                identity_store::mark_verified(ctx.conn, "33333333-3333-4333-8333-333333333333"),
                Err(ObscuraError::InvalidArgument { .. })
            ));
            Ok(())
        })
        .await
        .unwrap();

    // Test 2: Account-level identity change cascade on Alice when Bob resets his account
    let bob_new_identity = IdentityKeyPair::generate(&mut rand::rng());
    let bob_new_keys = prekeys::generate_provisioning_keys(bob_new_identity, 2_000)
        .await
        .unwrap();
    let bob_new_dev = "22222222-2222-4222-8222-2222222222d9";
    let new_bundle = PreKeyBundle::new(
        bob_new_keys.registration_id,
        libsignal_protocol::DeviceId::new(1).unwrap(),
        None,
        bob_new_keys.signed_pre_key.id().unwrap(),
        bob_new_keys.signed_pre_key.public_key().unwrap(),
        bob_new_keys.signed_pre_key.signature().unwrap(),
        bob_new_keys.last_resort_kyber_pre_key.id().unwrap(),
        bob_new_keys.last_resort_kyber_pre_key.public_key().unwrap(),
        bob_new_keys.last_resort_kyber_pre_key.signature().unwrap(),
        *bob_new_keys.identity.identity_key(),
    )
    .unwrap();

    alice_db
        .write_tx(move |ctx| {
            device_store::add(ctx.conn, bob_uid, bob_new_dev)?;
            let mut s = ctx.signal_store();
            let mut i = ctx.signal_store();
            block_on(process_prekey_bundle(
                &address_for(bob_new_dev),
                &address_for(alice_dev),
                &mut s,
                &mut i,
                &new_bundle,
                SystemTime::now(),
                &mut rand::rng(),
            ))
            .unwrap();
            // Old devices and old sessions of Bob must have been wiped by save_identity!
            let remaining_devs = device_store::devices_of(ctx.conn, bob_uid)?;
            assert_eq!(remaining_devs, vec![bob_new_dev.to_owned()]);
            assert!(!SignalStore::contains_session(ctx.conn, bob_dev1)?);
            assert!(SignalStore::contains_session(ctx.conn, bob_new_dev)?);
            Ok(())
        })
        .await
        .unwrap();

    assert_eq!(
        *effects.lock().unwrap(),
        vec![PostCommitEffect::Event(ClientEvent::IdentityChanged)]
    );

    // The replacement recorded a notice in the same transaction, and the verification no longer
    // matches the current key.
    alice_db
        .write_tx(move |ctx| {
            assert_eq!(
                identity_store::friend_identity(ctx.conn, bob_uid)?,
                FriendIdentity {
                    verification: IdentityVerification::ChangedSinceVerified,
                    unacknowledged_change: true,
                }
            );
            assert!(identity_store::acknowledge_change(ctx.conn, bob_uid)?);
            assert!(!identity_store::acknowledge_change(ctx.conn, bob_uid)?);
            assert_eq!(
                identity_store::friend_identity(ctx.conn, bob_uid)?,
                FriendIdentity {
                    verification: IdentityVerification::ChangedSinceVerified,
                    unacknowledged_change: false,
                }
            );
            assert!(identity_store::mark_verified(ctx.conn, bob_uid)?);
            assert_eq!(
                identity_store::friend_identity(ctx.conn, bob_uid)?.verification,
                IdentityVerification::Verified
            );
            assert!(identity_store::clear_verified(ctx.conn, bob_uid)?);
            assert!(!identity_store::clear_verified(ctx.conn, bob_uid)?);
            assert_eq!(
                identity_store::friend_identity(ctx.conn, bob_uid)?,
                FriendIdentity::default()
            );
            Ok(())
        })
        .await
        .unwrap();

    alice_db.shutdown().await;
    bob_db.shutdown().await;
}

#[tokio::test]
async fn prekey_rotation_refill_and_archive_stale_cleanup() {
    let db = DbHandle::open(None, &[], None).unwrap();
    let identity = IdentityKeyPair::generate(&mut rand::rng());
    let t0 = 1_000_000i64;
    let keys = prekeys::generate_provisioning_keys(identity, t0)
        .await
        .unwrap();
    db.write_tx(move |ctx| prekeys::install(ctx.conn, &keys))
        .await
        .unwrap();

    assert!(!prekeys::is_sync_due(&db, t0 + 1_000).await.unwrap());
    assert!(
        prekeys::is_sync_due(&db, t0 + prekeys::REFRESH_INTERVAL_MS)
            .await
            .unwrap()
    );

    // 1st rotation & refill at t1 = t0 + 3 days
    let t1 = t0 + 3 * 24 * 60 * 60 * 1000;
    let refill1 = prekeys::prepare_refill(
        &db,
        prekeys::PreKeyCounts {
            one_time: 5,
            kyber: 5,
        },
        t1,
    )
    .await
    .unwrap();
    assert!(refill1.signed_pre_key.is_some());
    assert!(refill1.last_resort_kyber_pre_key.is_some());
    assert_eq!(refill1.one_time_pre_keys.len(), 100);
    assert_eq!(refill1.kyber_pre_keys.len(), 100);
    prekeys::confirm_refill(&db, &refill1, t1).await.unwrap();

    // 2nd rotation & refill at t2 = t1 + 3 days (now we have 300 one-time keys, 200 of them stale at t1/t2)
    let t2 = t1 + 3 * 24 * 60 * 60 * 1000;
    let refill2 = prekeys::prepare_refill(
        &db,
        prekeys::PreKeyCounts {
            one_time: 2,
            kyber: 2,
        },
        t2,
    )
    .await
    .unwrap();
    prekeys::confirm_refill(&db, &refill2, t2).await.unwrap();

    // 3rd rotation & cleanup at t3 = t2 + 95 days:
    // - Signed prekeys: active (from t3), youngest archived (from t2, kept!), older archived (from t0 and t1, deleted!)
    // - One-time prekeys: 100 fresh (from t3) + 200 stale (from t0/t1 older than 90 days) -> keeps MIN_ONE_TIME_KEPT (200) total!
    let t3 = t2 + STALE_ONE_TIME_AGE_MS + ARCHIVE_AGE_MS + 10_000;
    let refill3 = prekeys::prepare_refill(
        &db,
        prekeys::PreKeyCounts {
            one_time: 0,
            kyber: 0,
        },
        t3,
    )
    .await
    .unwrap();
    prekeys::confirm_refill(&db, &refill3, t3).await.unwrap();

    db.read(|conn| {
        let signed = SignalStore::load_all_signed_pre_keys(conn)?;
        let last_resort = SignalStore::load_last_resort_kyber_pre_keys(conn)?;
        // Active (t3) + 1 youngest archived (t2) = 2
        assert_eq!(signed.len(), 2);
        assert_eq!(last_resort.len(), 2);

        let ec_count: i64 =
            conn.query_row("SELECT count(*) FROM signal_prekeys", [], |r| r.get(0))?;
        let kyber_ot_count: i64 = conn.query_row(
            "SELECT count(*) FROM signal_kyber_prekeys WHERE last_resort = 0",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(ec_count, MIN_ONE_TIME_KEPT);
        assert_eq!(kyber_ot_count, MIN_ONE_TIME_KEPT);
        Ok(())
    })
    .await
    .unwrap();

    db.shutdown().await;
}

#[tokio::test]
async fn content_store_profile_merge_expiry_sweep_and_history_sync() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("content.db");
    let cache_dir = dir.path().join("cache");
    let key = [0x42u8; 32];

    let db = DbHandle::open(Some(db_path.to_str().unwrap()), &key, None).unwrap();

    // Cache an attachment file that should be purged when its pix expires
    let cached_file = attachment::write_cached(&cache_dir, "att_exp", b"jpegdata").unwrap();
    assert!(cached_file.exists());

    let peer = "22222222-2222-4222-8222-222222222222";
    let self_id = "11111111-1111-4111-8111-111111111111";

    db.write_tx(move |ctx| {
        // Profile merge tie-breaker: higher updated_at wins; on tie, higher author_device_id wins
        assert!(content_store::upsert_profile_if_newer(
            ctx.conn,
            &ProfileItem {
                user_id: peer.to_owned(),
                author_device_id: "dev_b".to_owned(),
                updated_at: 100,
                display_name: "Bob B".to_owned(),
                bio: "b".to_owned(),
            },
        )?);
        assert!(!content_store::upsert_profile_if_newer(
            ctx.conn,
            &ProfileItem {
                user_id: peer.to_owned(),
                author_device_id: "dev_a".to_owned(),
                updated_at: 100,
                display_name: "Bob A".to_owned(),
                bio: "a".to_owned(),
            },
        )?);
        assert!(content_store::upsert_profile_if_newer(
            ctx.conn,
            &ProfileItem {
                user_id: peer.to_owned(),
                author_device_id: "dev_c".to_owned(),
                updated_at: 100,
                display_name: "Bob C".to_owned(),
                bio: "c".to_owned(),
            },
        )?);
        assert_eq!(
            content_store::get_profile(ctx.conn, peer)?
                .unwrap()
                .display_name,
            "Bob C"
        );

        for entry in [
            Entry {
                body: EntryBody::Message {
                    peer_user_id: peer.to_owned(),
                    viewed_at: Some(2_000),
                    text: "hello".to_owned(),
                },
                ..message("dm1", peer)
            },
            Entry {
                body: EntryBody::Pix {
                    peer_user_id: peer.to_owned(),
                    viewed_at: Some(2_000),
                    attachment: StoredAttachment {
                        id: "att_exp".to_owned(),
                        server_id: Some("server_att".to_owned()),
                        content_key: vec![1u8; 32],
                        nonce: vec![2u8; 12],
                        media_type: MediaType::Photo,
                    },
                    caption: Some("cap".to_owned()),
                    caption_meta: None,
                    display_duration: 5,
                },
                ..message("pix1", self_id)
            },
            Entry {
                body: EntryBody::Story {
                    content: "story text".to_owned(),
                    attachment: None,
                    caption_meta: None,
                },
                ..message("st1", peer)
            },
        ] {
            assert!(content_store::insert_entry(ctx.conn, &entry)?.is_some());
            assert!(content_store::insert_entry(ctx.conn, &entry)?.is_none());
        }
        Ok(())
    })
    .await
    .unwrap();

    // Export snapshot before expiry and import into a second database
    let snapshot = db
        .read(|conn| Ok(history_sync::export_snapshot(conn, 3_000)?.unwrap()))
        .await
        .unwrap();
    let db2 = DbHandle::open(None, &[], None).unwrap();
    db2.write_tx(move |ctx| {
        history_sync::import_snapshot(ctx.conn, snapshot.clone(), 3_000)?;
        let copied = history_sync::export_snapshot(ctx.conn, 3_000)?;
        assert_eq!(copied, Some(snapshot));
        assert_eq!(
            content_store::get_conversation_items(ctx.conn, 3_000)?.len(),
            2
        );
        assert_eq!(content_store::get_stories(ctx.conn, 3_000)?.len(), 1);
        assert_eq!(content_store::get_profiles(ctx.conn)?.len(), 1);
        Ok(())
    })
    .await
    .unwrap();
    db2.shutdown().await;

    // Sweep expired at a future timestamp
    let sweep_time = 100_000_000_000i64;
    let unused = db
        .write_tx(move |ctx| content_store::sweep_expired_in_tx(ctx, sweep_time))
        .await
        .unwrap();
    assert_eq!(unused, ["att_exp"]);
    for id in unused {
        attachment::purge_cached(&cache_dir, &id).unwrap();
        db.write_tx(move |ctx| content_store::remove_unused_attachment(ctx.conn, &id))
            .await
            .unwrap();
    }
    assert!(!cached_file.exists());

    // Erased tombstones prevent re-inserting swept entries, but only their author's
    db.write_tx(|ctx| {
        for wire_id in ["dm1", "st1"] {
            assert!(content_store::insert_entry(ctx.conn, &message(wire_id, peer))?.is_none());
            assert!(content_store::insert_entry(ctx.conn, &message(wire_id, self_id))?.is_some());
        }
        Ok(())
    })
    .await
    .unwrap();

    // FriendStore & DeviceStore conflict checks
    db.write_tx(move |ctx| {
        friend_store::replace(
            ctx,
            &FriendList {
                version: 7,
                friends: vec![Friend {
                    user_id: peer.to_owned(),
                    username: "bob".to_owned(),
                    status: FriendStatus::Accepted,
                    identity: FriendIdentity::default(),
                }],
            },
            sweep_time,
        )?;
        assert_eq!(friend_store::version(ctx.conn)?, 7);
        device_store::add(ctx.conn, peer, "shared_dev")?;
        assert!(matches!(
            device_store::add(ctx.conn, self_id, "shared_dev"),
            Err(ObscuraError::ProtocolViolation { .. })
        ));
        Ok(())
    })
    .await
    .unwrap();

    db.shutdown().await;
}

fn message(wire_id: &str, author_user_id: &str) -> Entry {
    Entry {
        wire_id: wire_id.to_owned(),
        author_user_id: author_user_id.to_owned(),
        sent_at: 1_000,
        body: EntryBody::Message {
            peer_user_id: "bob".to_owned(),
            viewed_at: None,
            text: "hi".to_owned(),
        },
    }
}

fn profile(display_name: &str) -> ProfileItem {
    ProfileItem {
        user_id: "alice".to_owned(),
        author_device_id: "phone".to_owned(),
        updated_at: 1_000,
        display_name: display_name.to_owned(),
        bio: String::new(),
    }
}

const NOW: i64 = 2_000;

/// Alice's phone, with what she owes and the effects of it.
struct Phone {
    db: DbHandle,
    effects: Arc<Mutex<Vec<PostCommitEffect>>>,
}

impl Phone {
    async fn new() -> Self {
        let effects: Arc<Mutex<Vec<PostCommitEffect>>> = Arc::default();
        let sink = Arc::clone(&effects);
        let dispatcher = Arc::new(move |effect| sink.lock().unwrap().push(effect));
        let db = DbHandle::open(None, &[], Some(dispatcher)).unwrap();
        db.write_tx(|ctx| {
            let local = LocalDevice {
                device_id: "phone".to_owned(),
                primary_device_id: "phone".to_owned(),
            };
            device_store::store_local(ctx.conn, "alice", &local)
        })
        .await
        .unwrap();
        Self { db, effects }
    }

    async fn owe_entry(&self, entry: Entry, recipients: &[&str]) -> i64 {
        let recipients = owned(recipients);
        self.db
            .write_tx(move |ctx| {
                let id = content_store::insert_entry(ctx.conn, &entry)?.unwrap();
                outbox::owe_entry(ctx, id, &recipients)?;
                Ok(id)
            })
            .await
            .unwrap()
    }

    async fn owe_profile(&self, display_name: &str, recipients: &[&str]) {
        let (profile, recipients) = (profile(display_name), owned(recipients));
        self.db
            .write_tx(move |ctx| {
                content_store::insert_profile(ctx.conn, &profile)?;
                outbox::owe_fact(ctx, Fact::Profile, &recipients)
            })
            .await
            .unwrap();
    }

    async fn owed(&self) -> Vec<(Owed, Outgoing)> {
        self.db
            .read(|conn| {
                let mut all = Vec::new();
                for owed in outbox::all_owed(conn, NOW)? {
                    let outgoing = outbox::build(conn, &owed, "alice", NOW)?.unwrap();
                    all.push((owed, outgoing));
                }
                Ok(all)
            })
            .await
            .unwrap()
    }

    async fn settle(&self, (owed, outgoing): &(Owed, Outgoing), recipient: &str, outcome: Outcome) {
        let (owed, outgoing, recipient) = (owed.clone(), outgoing.clone(), recipient.to_owned());
        self.db
            .write_tx(move |ctx| outbox::settle(ctx, &owed, &outgoing, &[recipient], outcome))
            .await
            .unwrap();
    }

    async fn status(&self, id: i64) -> Option<DeliveryStatus> {
        let stored = self
            .db
            .read(move |conn| content_store::get_entry(conn, id, NOW))
            .await;
        stored.unwrap().unwrap().delivery
    }

    fn changes(&self) -> usize {
        let effects = self.effects.lock().unwrap();
        effects
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    PostCommitEffect::Event(ClientEvent::DeliveryChanged { .. })
                )
            })
            .count()
    }
}

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| (*n).to_owned()).collect()
}

#[tokio::test]
async fn a_fact_is_owed_once_and_sent_as_it_stands() {
    let phone = Phone::new().await;
    phone.owe_profile("Old", &["bob", "carol"]).await;
    let sent = phone.owed().await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, Owed::Profile);
    assert_eq!(sent[0].1.message, profile("Old").to_client_message());

    phone.owe_profile("New", &["bob"]).await;
    for recipient in ["bob", "carol"] {
        phone.settle(&sent[0], recipient, Outcome::Sent).await;
    }
    let left = phone.owed().await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].1.recipients, ["bob"]);
    assert_eq!(left[0].1.message, profile("New").to_client_message());

    phone.settle(&left[0], "bob", Outcome::Refused).await;
    assert_eq!(phone.owed().await, left);
    phone.settle(&left[0], "bob", Outcome::Sent).await;
    assert!(phone.owed().await.is_empty());
}

#[tokio::test]
async fn an_entry_remembers_what_became_of_it() {
    use DeliveryStatus::{Failed, Sending, Sent};
    let phone = Phone::new().await;
    let dm = phone
        .owe_entry(message("dm_1", "alice"), &["bob", "alice"])
        .await;
    assert_eq!(phone.status(dm).await, Some(Sending));
    let sent = phone.owed().await.remove(0);
    assert_eq!(
        Some(sent.1.message.clone()),
        message("dm_1", "alice").to_client_message()
    );

    phone.settle(&sent, "alice", Outcome::Sent).await;
    assert_eq!(phone.status(dm).await, Some(Sending));
    assert_eq!(phone.changes(), 0);

    for _ in 0..2 {
        phone.settle(&sent, "bob", Outcome::Refused).await;
        assert_eq!(phone.status(dm).await, Some(Failed));
        assert_eq!(phone.changes(), 1);
    }
    assert_eq!(phone.owed().await[0].1.recipients, ["bob"]);

    phone.settle(&sent, "bob", Outcome::Sent).await;
    assert_eq!(phone.status(dm).await, Some(Sent));
    assert_eq!(phone.changes(), 2);
    assert!(phone.owed().await.is_empty());

    let to_self = phone.owe_entry(message("dm_2", "alice"), &["alice"]).await;
    assert_eq!(phone.status(to_self).await, None);
}

#[tokio::test]
async fn cancelling_a_recipient_keeps_what_never_arrived_on_record() {
    let phone = Phone::new().await;
    phone.owe_profile("Alice", &["bob"]).await;
    let both = phone
        .owe_entry(message("st_1", "alice"), &["bob", "carol"])
        .await;
    let bob_only = phone.owe_entry(message("dm_1", "alice"), &["bob"]).await;
    let under_way = phone.owed().await.pop().unwrap();
    phone
        .db
        .write_tx(|ctx| {
            outbox::owe_receipt(ctx, "bob", "dm_9", NOW, [&"bob".to_owned()])?;
            outbox::cancel_recipient(ctx, "bob")
        })
        .await
        .unwrap();

    let left = phone.owed().await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].1.recipients, ["carol"]);
    assert_eq!(phone.status(both).await, Some(DeliveryStatus::Sending));
    assert_eq!(phone.status(bob_only).await, Some(DeliveryStatus::Failed));

    phone.settle(&under_way, "bob", Outcome::Refused).await;
    assert_eq!(phone.status(bob_only).await, Some(DeliveryStatus::Failed));
    phone.settle(&under_way, "bob", Outcome::Sent).await;
    assert_eq!(phone.status(bob_only).await, Some(DeliveryStatus::Sent));
}

#[tokio::test]
async fn an_entry_is_told_apart_by_its_author_and_takes_its_deliveries_with_it() {
    let phone = Phone::new().await;
    let own = phone.owe_entry(message("same", "alice"), &["bob"]).await;
    let story = Entry {
        sent_at: 1,
        body: EntryBody::Story {
            content: "x".to_owned(),
            attachment: None,
            caption_meta: None,
        },
        ..message("same", "bob")
    };
    let story_expired = STORY_MAX_AGE_MS + 1;
    let sweep = async |now| {
        phone
            .db
            .write_tx(move |ctx| content_store::sweep_expired_in_tx(ctx, now))
            .await
            .unwrap()
    };
    phone
        .db
        .write_tx(move |ctx| content_store::insert_entry(ctx.conn, &story))
        .await
        .unwrap()
        .expect("another author may use the same id");
    sweep(story_expired).await;
    assert_eq!(phone.status(own).await, Some(DeliveryStatus::Sending));

    sweep(1_000 + MAX_EPHEMERAL_AGE_MS).await;
    let rows: i64 = phone
        .db
        .read(|conn| Ok(conn.query_row("SELECT count(*) FROM deliveries", [], |r| r.get(0))?))
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn processed_envelopes_are_forgotten_once_they_cannot_come_again() {
    let phone = Phone::new().await;
    for (now, still_known) in [
        (NOW + MAX_EPHEMERAL_AGE_MS - 1, true),
        (NOW + MAX_EPHEMERAL_AGE_MS, false),
    ] {
        let known = phone
            .db
            .write_tx(move |ctx| {
                content_store::record_envelope(ctx.conn, "env", NOW)?;
                content_store::sweep_expired_in_tx(ctx, now)?;
                content_store::contains_envelope(ctx.conn, "env")
            })
            .await
            .unwrap();
        assert_eq!(known, still_known);
    }
}

#[tokio::test]
async fn the_file_shrinks_once_its_contents_are_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shrink.db");
    let db = DbHandle::open(path.to_str(), &[7; 32], None).unwrap();
    db.compact().await.unwrap();
    let size = || std::fs::metadata(&path).unwrap().len();
    let empty = size();
    db.write_tx(|ctx| {
        ctx.conn.execute(
            "INSERT INTO signal_prekeys (id, record) VALUES (1, zeroblob(4000000))",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    db.compact().await.unwrap();
    assert!(size() > 4_000_000);
    db.write_tx(|ctx| Ok(ctx.conn.execute("DELETE FROM signal_prekeys", [])?))
        .await
        .unwrap();
    db.compact().await.unwrap();
    assert!(size() < empty + 50_000);
    db.shutdown().await;
}

#[tokio::test]
async fn effects_survive_a_cancelled_caller() {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    let db = DbHandle::open(
        None,
        &[],
        Some(Arc::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
        })),
    )
    .unwrap();
    let write = db.write_tx(|ctx| {
        ctx.push_effect(PostCommitEffect::DeliveryOwed(Lane::Devices));
        ctx.push_event(ClientEvent::FriendsChanged);
        Ok(())
    });
    // Polled once: queued, then dropped before the reply.
    tokio::select! {
        biased;
        _ = write => {}
        () = std::future::ready(()) => {}
    }
    db.read(|_| Ok(())).await.unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn every_table_enforces_its_column_types() {
    let db = DbHandle::open(None, &[], None).unwrap();
    let loose: Vec<String> = db
        .read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT name FROM pragma_table_list
                 WHERE schema = 'main' AND type = 'table' AND NOT strict
                   AND name NOT LIKE 'sqlite!_%' ESCAPE '!'",
            )?;
            let names = stmt.query_map([], |r| r.get(0))?;
            Ok(names.collect::<Result<_, _>>()?)
        })
        .await
        .unwrap();
    assert!(loose.is_empty(), "{loose:?}");
}
