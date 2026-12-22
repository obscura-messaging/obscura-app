import Darwin
import Foundation

/// App Group resources shared between the main app and the Notification Service Extension.
enum SharedContainer {

    /// The main app's bundle identifier, derived consistently in both the app
    /// (`dev.barrelmaker.obscura.dev`) and its Notification Service Extension
    /// (`dev.barrelmaker.obscura.dev.NotificationService`).
    static let appBundleId: String = {
        let id = Bundle.main.bundleIdentifier ?? "dev.barrelmaker.obscura.dev"
        let suffix = ".NotificationService"
        return id.hasSuffix(suffix) ? String(id.dropLast(suffix.count)) : id
    }()

    /// The App Group identifier. Must match the entitlement in `Obscura.entitlements` and
    /// `NotificationService.entitlements` **and** a group registered against the team in the
    /// Apple Developer portal — an unregistered group silently yields a `nil` container rather
    /// than a build error, which is what `isAvailable` below is for.
    static let appGroupId = "group.\(appBundleId)"

    /// The shared container, or `nil` when the entitlement is absent or unprovisioned.
    static var containerURL: URL? {
        FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: appGroupId)
    }

    /// Whether the App Group is actually usable in this build.
    ///
    /// This is a *runtime* question, not a compile-time one: the entitlement can be present in the
    /// file and still not provisioned by the profile the app was signed with. Everything below
    /// falls back to app-private storage when this is `false`.
    static var isAvailable: Bool { containerURL != nil }

    /// The keychain access group shared between the app and its Notification Service Extension.
    ///
    /// On iOS an App Group identifier is itself a valid keychain access group when the app carries
    /// the app-groups entitlement, so no team-id prefix is hardcoded here. If a build ever fails to
    /// find its items with this set, the alternative is a `keychain-access-groups` entitlement
    /// holding `$(AppIdentifierPrefix)dev.barrelmaker.obscura.shared` and that literal string here — note
    /// that adding that entitlement also makes its **first** entry the default access group for
    /// items that do not name one, so the app's own identifier must be listed first or existing
    /// items move out from under the code that wrote them.
    ///
    /// `nil` when the group is unavailable, which is exactly what both the core and `KeychainSession`
    /// treat as "use the default group".
    static var keychainAccessGroup: String? { isAvailable ? appGroupId : nil }

    /// Cross-process advisory `flock` coordinate so the main app holds `foreground.lock` while
    /// active in the foreground and the Notification Service Extension skips draining when the
    /// main app already owns the live WebSocket and database.
    enum ForegroundLock {
        private static let stateLock = NSLock()
        private static var fd: Int32 = -1
        private static var wantsLock = false
        private static var isAcquiring = false
        private static let acquireQueue = DispatchQueue(
            label: "dev.barrelmaker.obscura.foreground-lock",
            qos: .utility
        )

        private static var lockPath: String? {
            containerURL?.appendingPathComponent("foreground.lock").path
        }

        /// Acquire the exclusive advisory lock while the main app is foregrounded.
        /// Attempts a non-blocking acquire first so the main thread never stalls; if the NSE
        /// currently holds the lock during a drain, waits on a background queue and takes the
        /// lock once the NSE releases it (unless `release()` was called first).
        static func acquire() {
            guard let path = lockPath else { return }
            stateLock.lock()
            wantsLock = true
            if fd >= 0 || isAcquiring {
                stateLock.unlock()
                return
            }
            let newFd = open(path, O_CREAT | O_RDWR | O_CLOEXEC, 0o600)
            if newFd < 0 {
                stateLock.unlock()
                return
            }
            if flock(newFd, LOCK_EX | LOCK_NB) == 0 {
                fd = newFd
                stateLock.unlock()
                return
            }
            let err = errno
            close(newFd)
            if err == EWOULDBLOCK {
                isAcquiring = true
                stateLock.unlock()
                acquireQueue.async {
                    stateLock.lock()
                    let shouldProceed = wantsLock && fd < 0
                    if !shouldProceed {
                        isAcquiring = false
                    }
                    stateLock.unlock()
                    guard shouldProceed else { return }

                    let waitFd = open(path, O_CREAT | O_RDWR | O_CLOEXEC, 0o600)
                    guard waitFd >= 0 else {
                        stateLock.lock()
                        isAcquiring = false
                        stateLock.unlock()
                        return
                    }
                    if flock(waitFd, LOCK_EX) != 0 {
                        close(waitFd)
                        stateLock.lock()
                        isAcquiring = false
                        stateLock.unlock()
                        return
                    }
                    stateLock.lock()
                    isAcquiring = false
                    if wantsLock && fd < 0 {
                        fd = waitFd
                        stateLock.unlock()
                    } else {
                        stateLock.unlock()
                        flock(waitFd, LOCK_UN)
                        close(waitFd)
                    }
                }
            } else {
                stateLock.unlock()
            }
        }

        /// Non-blocking acquire used by the Notification Service Extension.
        /// Returns `false` if the main app (or another drain) holds the lock, or if the shared
        /// App Group container is unavailable.
        static func tryAcquire() -> Bool {
            guard let path = lockPath else { return false }
            stateLock.lock()
            defer { stateLock.unlock() }
            if fd >= 0 { return false }
            let newFd = open(path, O_CREAT | O_RDWR | O_CLOEXEC, 0o600)
            guard newFd >= 0 else { return false }
            if flock(newFd, LOCK_EX | LOCK_NB) == 0 {
                fd = newFd
                return true
            }
            close(newFd)
            return false
        }

        /// Release the advisory lock if held.
        static func release() {
            stateLock.lock()
            wantsLock = false
            let oldFd = fd
            fd = -1
            stateLock.unlock()
            if oldFd >= 0 {
                flock(oldFd, LOCK_UN)
                close(oldFd)
            }
        }
    }

    /// Log once at startup so a silently-unprovisioned group is visible.
    static func logStatus(_ log: (String) -> Void) {
        if let containerURL {
            log("[SharedContainer] App Group \(appGroupId) available at \(containerURL.path)")
        } else {
            log("[SharedContainer] App Group \(appGroupId) UNAVAILABLE — falling back to the "
                + "app-private container and the default keychain group. The app can run, but the "
                + "Notification Service Extension will not be able "
                + "to read this device's database or session. Check the entitlement and that the "
                + "group is registered in the Apple Developer portal.")
        }
    }
}
