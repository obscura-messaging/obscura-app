# Core rationale (`core/`)

Executable types, state machines, and tests in [`core/`](../core/),
[`server-proto/`](../server-proto/), and [`client-protocol/`](../client-protocol/)
are the authority on **what** `obscura-core` does. This document explains only
**why** the core's architecture and protocol invariants are shaped as they are.

## Why one Rust core replaces platform kits

Obscura shares its UI, state, and domain projections in TypeScript (`src/`),
while native hosts (`android/`, `ios/`) own OS lifecycle, permissions,
Keystore/Keychain, push, and React Native marshalling.

Implementing the client protocol and storage layer in one Rust crate
(`obscura-core`) over `libsignal-protocol` and `rusqlite` (SQLCipher) exported
via UniFFI avoids maintaining two parallel protocol, storage, and protobuf stacks:

- **One SQLite transaction for ratchet and content:** `SignalStore`,
  `DeviceStore`, `FriendStore`, and `ContentStore` share a single SQLCipher
  connection confined to one dedicated background actor thread per client
  (`DbHandle`). Decryption, identity-reset cascades, envelope deduplication, and
  content persistence commit or roll back together with `PRAGMA synchronous = FULL`
  and zero FFI round-trips inside the transaction.
- **Off-thread prekey generation:** Batch Kyber-1024 prekey generation runs on
  the blocking thread pool outside the SQLite actor thread so incoming messages
  never stall behind CPU-heavy key generation.
- **Post-commit foreign callbacks:** Database transactions return
  `PostCommitEffect` values that are dispatched only after `COMMIT` succeeds and
  all internal locks are released, preventing re-entrancy deadlocks and
  rolled-back event emissions.
- **OS-native HTTP and WebSocket I/O:** Rather than bundling a second TLS and
  networking stack in Rust, `obscura-core` owns endpoint routing, JSON/protobuf
  codecs, `Idempotency-Key` headers, 401 single-flight token refresh, 429/503
  `Retry-After` backoff, and WebSocket reconnection state, while delegating raw
  HTTP and WebSocket I/O to a thin foreign `Transport` trait (`OkHttp` on
  Android, `URLSession` on iOS, and an in-memory fake server in Rust tests).
- **Replace, never coexist:** Linking two copies of SQLCipher into an iOS binary
  causes flat-namespace symbol collisions on `sqlite3_*`, and shipping
  `libobscura_core` alongside `libsignal_jni` and `libsqlcipher` on Android
  duplicates native binaries.

## Why sessions, identity trust, and delivery work as they do

- **Account-level identity trust with reset cascade:** All devices on an account
  share one Signal identity key pair (generated on the primary and transferred
  in `LinkBundle`), while each device has its own device UUID, registration ID,
  prekeys, and pairwise Signal sessions. Resolving identity trust by `userId`
  through the `devices` directory means an account reset (`POST /v1/users/reset`)
  atomically drops all stale sessions and old device entries for that user and
  records an identity-change notice for that user in the same transaction.
- **Trust on first use, explicit verification, never blocking:** As in Signal,
  the first identity key seen for a user is trusted, and a later change is
  accepted rather than refused. An account reset is the only way to recover a
  lost primary and legitimately changes the key; refusing it would stop
  delivery both ways until the user acted, and blocking prompts teach users to
  tap through them. Instead, the decrypt transaction that replaces the key also
  records a notice, and the core emits `on_identity_changed` after `COMMIT`,
  so the change is never silent. Users who compare safety numbers mark a
  friend verified against the current key, so a later change shows as
  `ChangedSinceVerified` rather than quietly re-trusting. That state is derived
  from the verified and current keys, never stored, so it cannot disagree with
  them.
- **Account-level safety numbers:** Because every device shares the account's
  identity key, a safety number is computed per user, from each user's id and
  identity key with Signal's fingerprint format. It stays the same as devices
  are linked and unlinked and changes exactly when the account is reset.
  Verification is local to each device and is not synced: a linked device
  verifies for itself.
- **Targeted bundle fetches:** Fetching a prekey bundle consumes a one-time EC
  and Kyber prekey on the server. Once a user has entries in `devices`, the
  sender fetches bundles only for devices missing a local session (`GET /v1/keys/{userId}/devices/{deviceId}`)
  and never processes a bundle over an existing session, which would reset its
  ratchet.
- **Server-verified device coverage:** Grouping outbound submissions by
  `Recipient` (`user_id`, including self-sync) lets the server reject incomplete
  device sets with `device_mismatches` while settling complete recipients in the
  first round, so the sender discovers newly linked peer or own devices without
  polling.
- **One transactional outbox:** Committing a change locally and then trying the
  network once leaves devices disagreeing for good whenever the app dies or the
  request fails in between. Everything owed to another device is therefore a
  row written in the transaction that makes it owed, and one worker sends it
  until every device of that recipient has it. What the server itself is owed,
  uploads and the push token, works the same way. Delivery is at least once, which
  is safe because receivers ignore an entry, version or status they already
  have. Operations return once committed, so being offline is not an error,
  and the user's own devices are a recipient like any other. Typing signals
  are worthless late and are never queued.
- **Owed rows name things, they never copy them:** The message is built when it
  is sent. Friendships, the friend list and the profile are facts: only their
  current state matters and they never go stale, so they are owed until
  delivered, once per recipient. Entries and receipts are events and expire. A
  fact owed again while its old version is being sent gets a new sequence
  number, so that delivery does not settle it.
- **Uploads have a lane of their own:** A capture is stored encrypted, in the
  transaction that owes the entries using it, and those wait until it is
  uploaded. A second worker does that, so a long video holds up no messages.
  An attachment row holds either its ciphertext or its server id, never both,
  so whether it still has to be uploaded cannot be mistaken.
- **What became of an entry is recorded, not inferred:** Each recipient of an
  entry keeps a row until the entry is erased. If sent rows were simply
  removed, a refusal or a removed friend would look the same as success. Only
  the sending device has these rows, so the others make no claim. "Sent" means
  the server took it; whether the friend saw it is what the receipt says.
- **Peers' ids are only unique per author:** Whoever sends an entry picks its
  id, so entries are keyed by author and wire id, and everything local refers
  to a local row id. Otherwise a peer could erase or suppress somebody else's
  entry by reusing its id.
- **No lock is held across a request:** Each piece of background work runs one
  at a time, but a slow typing signal or prekey upload must not hold up
  messages or logout. Two sends to one user may therefore overlap, which is
  safe because the ratchet only moves inside database transactions.
- **Refusals wait, failures retry:** A request the server refuses fails the
  same way every time, so it is tried again only with the next delivery instead
  of on a timer, and never holds up other recipients or messages. The user sees
  it as not delivered meanwhile.
- **Removing a friend is silent:** The other side is not told, as that would
  announce the removal. The conversation is erased, because the app offers no way
  to reach a chat with someone who is not a friend. Sessions with their devices
  are kept: without one, whatever they still send could be neither read nor
  acknowledged, and would be redelivered until the server drops it.
- **Persist before ack:** Acknowledging an envelope deletes the server's copy,
  and decrypting spends the ratchet message key, so a redelivery cannot be read
  again. The decrypt transaction therefore also records the envelope and
  everything it causes, including a reply to a friend request. Effects are
  dispatched before anyone can read the commit, so none is lost if the caller
  is cancelled.
- **Expiry belongs to the core:** Nothing can be erased while the app is not
  running, so the core sweeps whenever it is: when a database is opened, on a
  timer, after a push, before iOS suspends it and at logout. Accounts nobody is
  signed in to are swept when the app starts, as nothing else would open them.
- **Retry-safe expiry and WAL truncation:** Keeping an unused attachment's row
  until its cached file is deleted (with `PRAGMA secure_delete = ON`) and
  truncating the WAL last guarantees that an interrupted sweep still purges
  cached media files on the next run, and that no deleted key lingers.
