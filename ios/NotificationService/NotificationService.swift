import Foundation
import ObscuraCore
import UserNotifications

private final class NseLogger: ObscuraLogger, @unchecked Sendable {
    func log(message: String) { NSLog("[ObscuraNSE] %@", message) }
    func decryptFailed(reason: String) { log(message: "decrypt failed: \(reason)") }
    func ackFailed(reason: String) { log(message: "ack failed: \(reason)") }
    func tokenRefreshFailed(attempt: Int32, reason: String) { log(message: "token refresh failed (\(attempt)): \(reason)") }
    func preKeySyncFailed(reason: String) { log(message: "prekey sync failed: \(reason)") }
    func identityChanged() { log(message: "identity changed for a peer") }
    func sessionEstablishFailed(reason: String) { log(message: "session establish failed: \(reason)") }
    func databaseError(store: String, operation: String, reason: String) { log(message: "db error \(store).\(operation): \(reason)") }
}

private final class NseEventListener: ClientEventListener, @unchecked Sendable {
    func onConnectionStateChanged(state: ConnectionState) {}
    func onAuthStateChanged(state: AuthState) {}
    func onFriendsChanged() {}
    func onIdentityChanged() {}
    func onFriendRequestReceived() {}
    func onContentReceived(kind: ContentKind) {}
    func onDeliveryChanged(kind: ContentKind) {}
    func onContentErased(kind: ContentKind) {}
    func onPeerTypingChanged(peerUserId: String, isTyping: Bool) {}
}

private final class NseAccountStorageHost: AccountStorageHost, @unchecked Sendable {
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

    /// Only the app sweeps signed-out accounts; it has the attachment cache.
    func storedAccounts() -> [String] { [] }

    func onDatabaseOpened(path: String) {
        try? FileManager.default.setAttributes(Self.protection, ofItemAtPath: path)
    }
}

final class NotificationService: UNNotificationServiceExtension {
    /// Leave headroom before Apple's ~30s extension termination limit for clean shutdown.
    private static let pushDrainBudgetMs: Int64 = 22_000

    private let stateLock = NSLock()
    private var contentHandler: ((UNNotificationContent) -> Void)?
    private var bestAttemptContent: UNMutableNotificationContent?
    private var drainTask: Task<Void, Never>?

    override func didReceive(
        _ request: UNNotificationRequest,
        withContentHandler contentHandler: @escaping (UNNotificationContent) -> Void
    ) {
        let bestAttempt = (request.content.mutableCopy() as? UNMutableNotificationContent)
            ?? UNMutableNotificationContent()
        bestAttempt.userInfo["screen"] = "chat"
        bestAttempt.threadIdentifier = "obscura_notice"

        guard SharedContainer.ForegroundLock.tryAcquire() else {
            contentHandler(bestAttempt)
            return
        }

        guard let apiURL = Bundle.main.object(forInfoDictionaryKey: "ObscuraAPIURL") as? String,
              !apiURL.isEmpty else {
            SharedContainer.ForegroundLock.release()
            contentHandler(bestAttempt)
            return
        }

        stateLock.lock()
        self.contentHandler = contentHandler
        self.bestAttemptContent = bestAttempt
        self.drainTask = Task { [weak self] in
            defer { SharedContainer.ForegroundLock.release() }
            let logger = NseLogger()
            let manager = SessionManager(
                config: SessionManagerConfig(
                    apiUrl: apiURL,
                    deviceName: "iOS",
                    attachmentCacheDir: nil,
                    pushPlatform: .apns
                ),
                storageHost: NseAccountStorageHost(),
                sessionStorage: KeychainSession(),
                transport: UrlSessionTransport(),
                logger: logger,
                eventListener: NseEventListener(),
                managerListener: nil,
                initialForeground: false
            )
            manager.appBackgrounded()
            let outcome = await manager.drainForPush(budgetMs: Self.pushDrainBudgetMs)
            await manager.discardClient()

            if let notice = outcome?.notice {
                bestAttempt.body = Self.noticeBody(notice)
            }
            self?.finish(with: bestAttempt, cancelTask: false)
        }
        stateLock.unlock()
    }

    override func serviceExtensionTimeWillExpire() {
        finish(with: nil, cancelTask: true)
    }

    private func finish(with content: UNNotificationContent?, cancelTask: Bool) {
        stateLock.lock()
        let handler = contentHandler
        let fallback = bestAttemptContent
        let task = drainTask
        contentHandler = nil
        bestAttemptContent = nil
        drainTask = nil
        stateLock.unlock()

        if cancelTask {
            task?.cancel()
        }
        if let handler, let finalContent = content ?? fallback {
            handler(finalContent)
        }
    }

    private static func noticeBody(_ notice: GenericNotice) -> String {
        switch notice {
        case .newPix: return "New pix"
        case .newMessage: return "New message"
        case .newFriendRequest: return "New friend request"
        }
    }
}
