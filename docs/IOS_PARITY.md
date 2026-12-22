# iOS status

iOS ships the same TypeScript application, Rust core, bridge surface, and push
lifecycle as Android ([`IOS_DISTRIBUTION.md`](IOS_DISTRIBUTION.md)).

- **Direct APNs + Notification Service Extension:** The main app registers for
  APNs on launch (when authorized) and after permission grant, delivering the
  hex device token to `pushTokenReceived` (`platform: "apns"`). Incoming
  mutable-content pushes wake the `NotificationService` app extension, which
  opens the shared App Group SQLCipher store and Keychain session, drains
  pending envelopes via `SessionManager.drainForPush`, and replaces the banner
  body with the generic notice chosen by the core (`New pix`, `New message`,
  `New friend request`).
- **Foreground coordination:** The main app holds an advisory `flock` on
  `foreground.lock` inside the shared App Group container while active so the
  extension skips draining when the main app already owns the WebSocket, and
  `AppDelegate` suppresses foreground banners while routing notification taps to
  `screen=chat`. Push privacy rules are in
  [`PUSH_NOTIFICATIONS.md`](PUSH_NOTIFICATIONS.md).

Simulator builds cannot exercise APNs or device signing.
