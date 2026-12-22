# Push notification rationale

## Why push wakes and local notifications are content-free

OS notification databases and cloud backups persist notification text and deep-link
extras outside the app's encrypted storage, and push providers (FCM/APNs) see
every push payload in transit.

- **Silent wakes only:** The server sends only a content-free wake signal so
  FCM/APNs never learn who sent a message, what model it was, or which
  conversation changed.
- **Generic local copy only:** Even after the device decrypts pending envelopes
  locally, notifications posted to the OS contain only generic copy (`New pix`,
  `New message`, `New friend request`) and a generic destination (`screen=chat`).
  Usernames, captions, message previews, thumbnails, and user/message IDs are
  never placed into OS notification payloads or tap intents.
- **Single notification slot:** Reusing one notification ID (on Android) or
  `threadIdentifier` (`obscura_notice` on iOS) avoids leaking a per-conversation
  history or sender grouping on the lock screen.
- **Process-scoped background drain:** On Android, an FCM data message wakes the
  process without mounting React Native; `ObscuraSession` restores the core
  session and asks the core to drain envelopes ([`CORE.md`](CORE.md)) within
  the service execution budget. On iOS, a direct APNs `mutable-content` push
  wakes the `NotificationService` app extension, which shares the App Group
  SQLCipher database (with `PRAGMA busy_timeout = 5000`) and Keychain session,
  skips draining when the main app holds `foreground.lock`, and otherwise drains
  within its extension budget before rewriting the alert body to generic copy.
- **The core picks the notice:** The drain reports at most one generic notice,
  and none if the app came to the foreground meanwhile. Deciding this once in
  the core keeps the privacy rule from depending on each host re-implementing
  it; hosts can only map a fixed enum to fixed copy, so Android and iOS share
  the same guarantee.

## Server contract

```text
PUT /v1/push-token
Authorization: Bearer <device-scoped JWT>
Content-Type: application/json

{ "token": "<fcm-or-apns-token>", "platform": "fcm" | "apns" }
```
