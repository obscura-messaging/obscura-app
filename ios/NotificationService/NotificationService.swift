import Foundation
import ObscuraCore
import UserNotifications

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
            let manager = SessionManager(
                config: SessionManagerConfig(
                    apiUrl: apiURL,
                    deviceName: "iOS",
                    attachmentCacheDir: nil,
                    pushPlatform: .apns
                ),
                storageHost: AccountStorage(sweepsStoredAccounts: false),
                sessionStorage: KeychainSession(),
                transport: UrlSessionTransport(),
                logger: CoreLogger(tag: "ObscuraNSE"),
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
