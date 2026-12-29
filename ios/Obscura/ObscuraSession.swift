import Foundation
import UIKit
import ObscuraCore

final class BridgeLogger: ObscuraLogger, @unchecked Sendable {
    func log(_ message: String) { NSLog("[ObscuraCore] %@", message) }
    func log(message: String) { log(message) }
    func decryptFailed(reason: String) { log("decrypt failed: \(reason)") }
    func ackFailed(reason: String) { log("ack failed: \(reason)") }
    func tokenRefreshFailed(attempt: Int32, reason: String) { log("token refresh failed (\(attempt)): \(reason)") }
    func preKeySyncFailed(reason: String) { log("prekey sync failed: \(reason)") }
    func identityChanged() { log("identity changed for a peer") }
    func sessionEstablishFailed(reason: String) { log("session establish failed: \(reason)") }
    func databaseError(store: String, operation: String, reason: String) { log("db error \(store).\(operation): \(reason)") }
}

private final class IosAccountStorageHost: AccountStorageHost, @unchecked Sendable {
    private static let protection = [
        FileAttributeKey.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication
    ]

    private static var baseDir: URL {
        let root = SharedContainer.containerURL
            ?? FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        return root.appendingPathComponent("ObscuraData")
    }

    func databasePath(account: String) throws -> String {
        let dataDirectory = Self.baseDir.appendingPathComponent(account).path
        do {
            try FileManager.default.createDirectory(
                atPath: dataDirectory,
                withIntermediateDirectories: true,
                attributes: Self.protection
            )
        } catch {
            throw ObscuraError.StorageFailed(reason: error.localizedDescription)
        }
        return (dataDirectory as NSString).appendingPathComponent("obscura.sqlite")
    }

    func databaseKey(account: String) throws -> Data {
        try DatabaseSecret.getOrCreate(
            userId: account,
            accessGroup: SharedContainer.keychainAccessGroup
        )
    }

    func discardAccountStorage(account: String) {
        let userDir = Self.baseDir.appendingPathComponent(account)
        try? FileManager.default.removeItem(at: userDir)
        DatabaseSecret.delete(userId: account, accessGroup: SharedContainer.keychainAccessGroup)
    }

    func storedAccounts() -> [String] {
        let accounts = (try? FileManager.default.contentsOfDirectory(atPath: Self.baseDir.path)) ?? []
        return accounts.filter {
            let database = Self.baseDir.appendingPathComponent($0).appendingPathComponent("obscura.sqlite")
            return FileManager.default.fileExists(atPath: database.path)
        }
    }

    func onDatabaseOpened(path: String) {
        try? FileManager.default.setAttributes(Self.protection, ofItemAtPath: path)
    }
}

private final class BackgroundTaskToken: @unchecked Sendable {
    private let lock = NSLock()
    private var id: UIBackgroundTaskIdentifier = .invalid

    func set(_ id: UIBackgroundTaskIdentifier) {
        lock.lock()
        self.id = id
        lock.unlock()
    }

    func end() {
        lock.lock()
        let current = id
        id = .invalid
        lock.unlock()
        guard current != .invalid else { return }
        if Thread.isMainThread {
            MainActor.assumeIsolated {
                UIApplication.shared.endBackgroundTask(current)
            }
        } else {
            Task { @MainActor in
                UIApplication.shared.endBackgroundTask(current)
            }
        }
    }
}

/** Thin iOS adapter over the core's `SessionManager`: wires Keychain keys, App Group paths, and OS lifecycle. */
@MainActor
final class ObscuraSession: ClientEventListener, SessionManagerListener {
    static let shared = ObscuraSession()
    private nonisolated static let apiURL: String = {
        guard let url = Bundle.main.object(forInfoDictionaryKey: "ObscuraAPIURL") as? String, !url.isEmpty else {
            fatalError("ObscuraAPIURL missing from Info.plist")
        }
        return url
    }()

    private nonisolated static var attachmentCacheDir: URL? {
        FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first?
            .appendingPathComponent("attachments")
    }

    var client: ObscuraClient? { manager.currentClient() }
    private(set) var appInForeground = true
    let logger = BridgeLogger()
    /// This device's name on the account, shown in device lists and on the primary when linking.
    let deviceName = UIDevice.current.model
    private let storage = KeychainSession()
    private let transport = UrlSessionTransport()
    private var manager: SessionManager!
    var onClientReplaced: ((ObscuraClient?) -> Void)?
    var onConnectionChanged: ((ConnectionState) -> Void)?
    var onAuthChanged: ((AuthState) -> Void)?
    var onFriendsListChanged: (() -> Void)?
    var onIdentityChangedCallback: (() -> Void)?
    var onContentReceivedCallback: ((ContentKind) -> Void)?
    var onDeliveryChangedCallback: ((ContentKind) -> Void)?
    var onContentErasedCallback: ((ContentKind) -> Void)?
    var onPeerTypingChangedCallback: ((String, Bool) -> Void)?
    var onAppStateChanged: ((Bool) -> Void)?
    private(set) var pendingPushToken: String?
    var onPushTokenReceived: ((String) -> Void)?
    private(set) var pendingLaunchScreen: String?
    var onLaunchedFrom: ((String) -> Void)?

    private init() {
        SharedContainer.logStatus { NSLog("%@", $0) }
        if appInForeground {
            SharedContainer.ForegroundLock.acquire()
        }
        manager = SessionManager(
            config: SessionManagerConfig(
                apiUrl: Self.apiURL,
                deviceName: deviceName,
                attachmentCacheDir: Self.attachmentCacheDir?.path,
                pushPlatform: .apns
            ),
            storageHost: IosAccountStorageHost(),
            sessionStorage: storage,
            transport: transport,
            logger: logger,
            eventListener: self,
            managerListener: self,
            initialForeground: appInForeground
        )
        observeAppLifecycle()
        manager.startRestore()
    }

    func replaceClient(username: String) async throws -> ObscuraClient {
        let fallback = try await manager.replaceClient(username: username)
        return client ?? fallback
    }

    func reuseOrReplaceClient(username: String) async throws -> ObscuraClient {
        let fallback = try await manager.reuseOrReplaceClient(username: username)
        return client ?? fallback
    }

    func readyClient() async throws -> ObscuraClient {
        let fallback = try await manager.readyClient()
        return client ?? fallback
    }

    func waitForRestore() async {
        await manager.waitForRestore()
    }

    func discardClient() async {
        await manager.discardClient()
    }

    func deliverPushToken(_ hex: String) {
        pendingPushToken = hex
        onPushTokenReceived?(hex)
    }

    func deliverLaunchIntent(screen: String) {
        pendingLaunchScreen = screen
        onLaunchedFrom?(screen)
    }

    func consumeLaunchIntent() -> String? {
        let screen = pendingLaunchScreen
        pendingLaunchScreen = nil
        return screen
    }

    // MARK: - SessionManagerListener

    nonisolated func onClientReplaced(client: ObscuraClient?) {
        Task { @MainActor in self.onClientReplaced?(client) }
    }

    // MARK: - ClientEventListener

    nonisolated func onConnectionStateChanged(state: ConnectionState) {
        Task { @MainActor in self.onConnectionChanged?(state) }
    }

    nonisolated func onAuthStateChanged(state: AuthState) {
        Task { @MainActor in self.onAuthChanged?(state) }
    }

    nonisolated func onFriendsChanged() {
        Task { @MainActor in self.onFriendsListChanged?() }
    }

    nonisolated func onIdentityChanged() {
        Task { @MainActor in self.onIdentityChangedCallback?() }
    }

    nonisolated func onFriendRequestReceived() {}

    nonisolated func onContentReceived(kind: ContentKind) {
        Task { @MainActor in self.onContentReceivedCallback?(kind) }
    }

    nonisolated func onDeliveryChanged(kind: ContentKind) {
        Task { @MainActor in self.onDeliveryChangedCallback?(kind) }
    }

    nonisolated func onContentErased(kind: ContentKind) {
        Task { @MainActor in self.onContentErasedCallback?(kind) }
    }

    nonisolated func onPeerTypingChanged(peerUserId: String, isTyping: Bool) {
        Task { @MainActor in self.onPeerTypingChangedCallback?(peerUserId, isTyping) }
    }

    // MARK: - App lifecycle
    //
    // The core decides when to connect, disconnect and notify; this forwards OS
    // presence and coordinates `SharedContainer.ForegroundLock` with the
    // Notification Service Extension so background push drains skip when the
    // main app is active in the foreground.

    private func observeAppLifecycle() {
        let center = NotificationCenter.default
        center.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.setForeground(true)
            }
        }
        center.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.setForeground(false)
            }
        }
    }

    private func setForeground(_ foreground: Bool) {
        appInForeground = foreground
        if foreground {
            SharedContainer.ForegroundLock.acquire()
            manager.appForegrounded()
            manager.startRestore()
            onAppStateChanged?(true)
        } else {
            manager.appBackgrounded()
            onAppStateChanged?(false)
            SharedContainer.ForegroundLock.release()
            suspendClientInBackground()
        }
    }

    private func suspendClientInBackground() {
        let token = BackgroundTaskToken()
        let taskId = UIApplication.shared.beginBackgroundTask(withName: "obscura.suspend") {
            token.end()
        }
        token.set(taskId)
        let manager = self.manager!
        Task {
            await manager.suspendClient()
            token.end()
        }
    }
}
