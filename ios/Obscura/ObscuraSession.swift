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

/** Owns the live client and forwards OS lifecycle to it. The core is the only session writer. */
@MainActor
final class ObscuraSession: ClientEventListener {
    static let shared = ObscuraSession()
    private nonisolated static let apiURL: String = {
        guard let url = Bundle.main.object(forInfoDictionaryKey: "ObscuraAPIURL") as? String, !url.isEmpty else {
            fatalError("ObscuraAPIURL missing from Info.plist")
        }
        return url
    }()

    private(set) var client: ObscuraClient?
    private var clientUsername: String?
    private(set) var appInForeground = true
    let logger = BridgeLogger()
    /// This device's name on the account, shown in device lists and on the primary when linking.
    let deviceName = UIDevice.current.model
    private let storage = KeychainSession()
    private let transport = UrlSessionTransport()
    private var restoreTask: Task<Void, Never>?
    var onClientReplaced: ((ObscuraClient?) -> Void)?
    var onConnectionChanged: ((ConnectionState) -> Void)?
    var onAuthChanged: ((AuthState) -> Void)?
    var onFriendsListChanged: (() -> Void)?
    var onIdentityChangedCallback: (() -> Void)?
    var onMessageReceivedCallback: ((EntryModel) -> Void)?
    var onPeerTypingChangedCallback: ((String, Bool) -> Void)?
    var onAppStateChanged: ((Bool) -> Void)?

    private init() {
        SharedContainer.logStatus { NSLog("%@", $0) }
        observeAppLifecycle()
        restoreTask = Task { [weak self] in
            guard let self else { return }
            defer { self.restoreTask = nil }
            await self.restorePersistedClient()
        }
    }

    private func restorePersistedClient() async {
        let storage = self.storage
        let transport = self.transport
        let logger = self.logger
        let deviceName = self.deviceName
        do {
            let loaded: (ObscuraClient, String)? = try await Task.detached(priority: .userInitiated) {
                guard let username = try storage.load()?.username else { return nil }
                guard !Task.isCancelled else { return nil }
                let opened = try Self.openUserClient(
                    username: username,
                    storage: storage,
                    transport: transport,
                    logger: logger,
                    listener: self,
                    deviceName: deviceName
                )
                return (opened, username.lowercased())
            }.value
            guard let (restored, storageName) = loaded else { return }
            if Task.isCancelled || client != nil {
                await restored.shutdown()
                return
            }
            forwardPresence(to: restored)
            client = restored
            clientUsername = storageName
            if !(await restored.restorePersistedSession()) {
                logger.log("No usable stored session")
            }
            if !Task.isCancelled && self.client === restored {
                onClientReplaced?(restored)
            }
        } catch {
            logger.log("Session restore failed: \(error)")
        }
    }

    private nonisolated static var baseDir: URL {
        let root = SharedContainer.containerURL
            ?? FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        return root.appendingPathComponent("ObscuraData")
    }

    private nonisolated static var attachmentCacheDir: URL? {
        FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first?
            .appendingPathComponent("attachments")
    }

    func makeUserClient(username: String) throws -> ObscuraClient {
        let opened = try Self.openUserClient(
            username: username,
            storage: storage,
            transport: transport,
            logger: logger,
            listener: self,
            deviceName: deviceName
        )
        forwardPresence(to: opened)
        return opened
    }

    private nonisolated static func openUserClient(
        username: String,
        storage: KeychainSession,
        transport: UrlSessionTransport,
        logger: BridgeLogger,
        listener: ClientEventListener,
        deviceName: String
    ) throws -> ObscuraClient {
        try validateUsername(username: username)
        // The server normalizes usernames; case variants must open the same database.
        let storageName = username.lowercased()
        do {
            return try openClient(
                storageName: storageName,
                storage: storage,
                transport: transport,
                logger: logger,
                listener: listener,
                deviceName: deviceName
            )
        } catch ObscuraError.DatabaseUndecryptable {
            logger.log("Database cannot be decrypted; discarding it")
            let userDir = baseDir.appendingPathComponent(storageName)
            try? FileManager.default.removeItem(at: userDir)
            if let cacheDir = attachmentCacheDir {
                try? FileManager.default.removeItem(at: cacheDir)
            }
            try? storage.clear()
            return try openClient(
                storageName: storageName,
                storage: storage,
                transport: transport,
                logger: logger,
                listener: listener,
                deviceName: deviceName
            )
        }
    }

    private nonisolated static func openClient(
        storageName: String,
        storage: KeychainSession,
        transport: UrlSessionTransport,
        logger: BridgeLogger,
        listener: ClientEventListener,
        deviceName: String
    ) throws -> ObscuraClient {
        let dataDirectory = baseDir.appendingPathComponent(storageName).path
        let protection = [FileAttributeKey.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication]
        try FileManager.default.createDirectory(
            atPath: dataDirectory,
            withIntermediateDirectories: true,
            attributes: protection
        )
        let dbPath = (dataDirectory as NSString).appendingPathComponent("obscura.sqlite")
        let key = try DatabaseSecret.getOrCreate(
            userId: storageName,
            accessGroup: SharedContainer.keychainAccessGroup
        )
        let config = ObscuraClientConfig(
            apiUrl: apiURL,
            databasePath: dbPath,
            databaseKey: key,
            deviceName: deviceName,
            attachmentCacheDir: attachmentCacheDir?.path
        )
        let opened = try ObscuraClient.open(
            config: config,
            sessionStorage: storage,
            transport: transport,
            logger: logger,
            listener: listener
        )
        try FileManager.default.setAttributes(protection, ofItemAtPath: dbPath)
        return opened
    }

    func replaceClient(username: String) async throws -> ObscuraClient {
        try validateUsername(username: username)
        restoreTask?.cancel()
        await restoreTask?.value
        restoreTask = nil
        if let previous = client {
            client = nil
            clientUsername = nil
            do {
                try await previous.logout()
            } catch {
                await previous.shutdown()
                throw error
            }
            await previous.shutdown()
        }
        let next = try makeUserClient(username: username)
        client = next
        clientUsername = username.lowercased()
        onClientReplaced?(next)
        return next
    }

    func reuseOrReplaceClient(username: String) async throws -> ObscuraClient {
        restoreTask?.cancel()
        await restoreTask?.value
        restoreTask = nil
        let storageName = username.lowercased()
        if let existing = client, clientUsername == storageName, existing.authState() == .loggedOut {
            return existing
        }
        return try await replaceClient(username: username)
    }

    func readyClient() async throws -> ObscuraClient {
        await waitForRestore()
        guard let client else { throw ObscuraError.NotAuthenticated }
        return client
    }

    func waitForRestore() async {
        await restoreTask?.value
    }

    func discardClient() async {
        restoreTask?.cancel()
        await restoreTask?.value
        restoreTask = nil
        let previous = client
        client = nil
        clientUsername = nil
        if let previous {
            await previous.shutdown()
        }
        onClientReplaced?(nil)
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

    nonisolated func onMessageReceived(model: EntryModel) {
        Task { @MainActor in self.onMessageReceivedCallback?(model) }
    }

    nonisolated func onPeerTypingChanged(peerUserId: String, isTyping: Bool) {
        Task { @MainActor in self.onPeerTypingChangedCallback?(peerUserId, isTyping) }
    }

    // MARK: - App lifecycle
    //
    // The core decides when to connect, disconnect and notify; this only
    // forwards OS presence. When APNs token delivery lands (docs/IOS_PARITY.md),
    // the silent-push handler awaits `readyClient().drainForPush(budgetMs:)` and
    // posts the returned `notice`, mapped to generic copy, in one notification slot.

    private func observeAppLifecycle() {
        let center = NotificationCenter.default
        center.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor in self?.setForeground(true) }
        }
        center.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor in self?.setForeground(false) }
        }
    }

    private func setForeground(_ foreground: Bool) {
        appInForeground = foreground
        onAppStateChanged?(foreground)
        if let client { forwardPresence(to: client) }
    }

    private func forwardPresence(to client: ObscuraClient) {
        if appInForeground { client.appForegrounded() } else { client.appBackgrounded() }
    }
}
