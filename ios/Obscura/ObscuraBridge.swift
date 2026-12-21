import Foundation
import React
import ObscuraCore
import AVFoundation
import UIKit
import ImageIO
import UniformTypeIdentifiers
import UserNotifications

private extension ConnectionState {
    var jsValue: String {
        switch self {
        case .disconnected: return "disconnected"
        case .connecting: return "connecting"
        case .connected: return "connected"
        case .reconnecting: return "reconnecting"
        }
    }
}

private extension AuthState {
    var jsValue: String {
        switch self {
        case .loggedOut: return "loggedOut"
        case .authenticated: return "authenticated"
        }
    }
}

private extension EntryModel {
    var jsValue: String {
        switch self {
        case .directMessage: return "directMessage"
        case .pix: return "pix"
        case .seen: return "seen"
        case .story: return "story"
        case .profile: return "profile"
        }
    }
}

private extension FriendStatus {
    var jsValue: String {
        switch self {
        case .pendingSent: return "pending_sent"
        case .pendingReceived: return "pending_received"
        case .accepted: return "accepted"
        }
    }
}

private extension IdentityVerification {
    var jsValue: String {
        switch self {
        case .unverified: return "unverified"
        case .verified: return "verified"
        case .changedSinceVerified: return "changedSinceVerified"
        }
    }
}

private extension MediaType {
    init(wire: String?) {
        self = wire == "video" ? .video : .photo
    }

    var jsValue: String {
        switch self {
        case .photo: return "photo"
        case .video: return "video"
        }
    }
}

@MainActor
@objc(ObscuraBridge)
final class ObscuraBridge: RCTEventEmitter {
    private static weak var shared: ObscuraBridge?
    private static var didSweepProcessedCache = false

    private var hasListeners = false
    private var authenticating = false

    /// The link this device is waiting on. Its secrets never cross to JS, which holds only the code.
    private struct PendingLink {
        let client: ObscuraClient
        let request: LinkRequest
    }
    private var pendingLink: PendingLink?
    private var linkTask: Task<Void, Never>?

    /// Consume-once cold-start deep-link target. Notification callbacks do not
    /// populate it until iOS push delivery is implemented.
    static var pendingLaunchScreen: String?

    override init() {
        super.init()
        ObscuraBridge.shared = self
        // Process foreground/background -> appStateChanged event.
        ObscuraSession.shared.onAppStateChanged = { [weak self] active in
            self?.emit(.appStateChanged, ["state": active ? "active" : "background"])
        }
        ObscuraSession.shared.onConnectionChanged = { [weak self] state in
            self?.emit(.connectionChanged, ["state": state.jsValue])
        }
        ObscuraSession.shared.onAuthChanged = { [weak self] state in
            self?.emit(.authStateChanged, ["state": state.jsValue])
        }
        ObscuraSession.shared.onFriendsListChanged = { [weak self] in
            self?.emit(.friendsChanged)
        }
        ObscuraSession.shared.onIdentityChangedCallback = { [weak self] in
            self?.emit(.identityChanged)
        }
        ObscuraSession.shared.onMessageReceivedCallback = { [weak self] model in
            self?.emit(.messageReceived, ["model": model.jsValue])
        }
        ObscuraSession.shared.onPeerTypingChangedCallback = { [weak self] peerUserId, isTyping in
            self?.emit(.typingChanged, ["peerUserId": peerUserId, "typing": isTyping])
        }
        // Re-subscribe when the live client is swapped (login/register/restore).
        ObscuraSession.shared.onClientReplaced = { [weak self] client in
            self?.bindEvents(client)
        }
        bindEvents(ObscuraSession.shared.client)
        if !ObscuraBridge.didSweepProcessedCache {
            ObscuraBridge.didSweepProcessedCache = true
            Task.detached(priority: .utility) {
                ObscuraBridge.sweepOrphanedProcessedImages()
            }
        }
    }

    @objc nonisolated override static func requiresMainQueueSetup() -> Bool { true }
    @objc override var methodQueue: DispatchQueue! { .main }

    /// Single named stream; payloads are discriminated by `type`.
    override func supportedEvents() -> [String]! { ["ObscuraEvent"] }

    override func startObserving() { hasListeners = true }
    override func stopObserving() { hasListeners = false }

    // MARK: - Emission

    /// Matches the event union in `src/native/ObscuraModule.ts`.
    private enum BridgeEvent: String {
        case connectionChanged, authStateChanged, appStateChanged
        case launchedFrom, friendsChanged, identityChanged, messageReceived
        case typingChanged, pushTokenReceived
    }

    /// Emit one `ObscuraEvent`. Folds `type` into the payload, matching Android's
    /// `emit(type) { … }` helper. No-ops until JS has a listener attached.
    private func emit(_ event: BridgeEvent, _ fields: [String: Any] = [:]) {
        guard hasListeners else { return }
        var body = fields
        body["type"] = event.rawValue
        sendEvent(withName: "ObscuraEvent", body: body)
    }

    /// Reject a promise, preferring an `ObscuraError`'s stable `errorCode` over the
    /// per-method `fallbackCode` so JS can branch on *what* failed (e.g. "NOT_PRIMARY")
    /// rather than parse a message. Mirrors Android's `Promise.rejectKit`.
    nonisolated func rejectKit(_ reject: @escaping RCTPromiseRejectBlock, _ fallbackCode: String, _ error: Error) {
        if let err = error as? ObscuraError {
            reject(errorCode(err: err), errorMessage(err: err), err)
        } else {
            reject(fallbackCode, error.localizedDescription, error)
        }
    }

    // MARK: - Core event stream -> JS

    private func bindEvents(_ client: ObscuraClient?) {
        guard let client else {
            emit(.authStateChanged, ["state": "loggedOut"])
            emit(.connectionChanged, ["state": "disconnected"])
            return
        }
        emit(.authStateChanged, ["state": client.authState().jsValue])
        emit(.connectionChanged, ["state": client.connectionState().jsValue])
        emit(.friendsChanged)
    }

    /// `Friend` -> the `{ userId, username, status, identity }` shape JS expects.
    static func friendDict(_ f: Friend) -> [String: Any] {
        [
            "userId": f.userId,
            "username": f.username,
            "status": f.status.jsValue,
            "identity": [
                "verification": f.identity.verification.jsValue,
                "unacknowledgedChange": f.identity.unacknowledgedChange,
            ] as [String: Any],
        ]
    }

    var client: ObscuraClient {
        get async throws { try await ObscuraSession.shared.readyClient() }
    }

    @discardableResult
    private func authenticate(_ resolve: @escaping RCTPromiseResolveBlock,
                              _ reject: @escaping RCTPromiseRejectBlock,
                              _ code: String, _ operation: @escaping () async throws -> Any?) -> Task<Void, Never>? {
        guard !authenticating else {
            rejectKit(reject, code, ObscuraError.InvalidArgument(reason: "Authentication already in progress"))
            return nil
        }
        authenticating = true
        return Task {
            defer { authenticating = false }
            do { resolve(try await operation()) }
            catch where Task.isCancelled { reject("CANCELLED", "Cancelled", error) }
            catch { rejectKit(reject, code, error) }
        }
    }
}

// MARK: - Auth + state reads

extension ObscuraBridge {

    @objc(registerUser:password:resolver:rejecter:)
    func registerUser(_ username: String, password: String,
                      resolver resolve: @escaping RCTPromiseResolveBlock,
                      rejecter reject: @escaping RCTPromiseRejectBlock) {
        authenticate(resolve, reject, "REGISTER_ERROR") {
            let c = try await ObscuraSession.shared.replaceClient(username: username)
            try await c.register(username: username, password: password)
            return nil
        }
    }

    @objc(login:password:resolver:rejecter:)
    func login(_ username: String, password: String,
               resolver resolve: @escaping RCTPromiseResolveBlock,
               rejecter reject: @escaping RCTPromiseRejectBlock) {
        authenticate(resolve, reject, "LOGIN_ERROR") {
            let c = try await ObscuraSession.shared.replaceClient(username: username)
            switch try await c.login(username: username, password: password) {
            case .existingDevice: return "existingDevice"
            case .linkRequired: return "linkRequired"
            case .deviceMismatch: return "deviceMismatch"
            case .invalidCredentials: return "invalidCredentials"
            }
        }
    }

    @objc(resetAccount:password:resolver:rejecter:)
    func resetAccount(_ username: String, password: String,
                      resolver resolve: @escaping RCTPromiseResolveBlock,
                      rejecter reject: @escaping RCTPromiseRejectBlock) {
        authenticate(resolve, reject, "RESET_ERROR") {
            let c = try await ObscuraSession.shared.replaceClient(username: username)
            try await c.resetAccount(username: username, password: password)
            return nil
        }
    }

    @objc(beginLink:password:resolver:rejecter:)
    func beginLink(_ username: String, password: String,
                   resolver resolve: @escaping RCTPromiseResolveBlock,
                   rejecter reject: @escaping RCTPromiseRejectBlock) {
        pendingLink = nil
        linkTask = authenticate(resolve, reject, "LINK_ERROR") {
            let c = try await ObscuraSession.shared.reuseOrReplaceClient(username: username)
            let request = try await c.beginLink(username: username, password: password, deviceName: ObscuraSession.shared.deviceName)
            self.pendingLink = PendingLink(client: c, request: request)
            return request.code()
        }
    }

    /// Cancellable with `cancelLink`; the core bounds the wait by the link session's expiry.
    @objc(completeLink:rejecter:)
    func completeLink(_ resolve: @escaping RCTPromiseResolveBlock,
                      rejecter reject: @escaping RCTPromiseRejectBlock) {
        let pending = pendingLink
        pendingLink = nil
        guard let pending, pending.client === ObscuraSession.shared.client else {
            rejectKit(reject, "LINK_ERROR", ObscuraError.InvalidArgument(reason: "No link in progress"))
            return
        }
        linkTask = authenticate(resolve, reject, "LINK_ERROR") {
            try await pending.client.completeLink(request: pending.request)
            return nil
        }
    }

    /// Resolves once a waiting `completeLink` has settled, so the next auth call does not race it.
    @objc(cancelLink:rejecter:)
    func cancelLink(_ resolve: @escaping RCTPromiseResolveBlock,
                    rejecter reject: @escaping RCTPromiseRejectBlock) {
        pendingLink = nil
        let task = linkTask
        linkTask = nil
        task?.cancel()
        Task {
            await ObscuraSession.shared.client?.cancelLink()
            await task?.value
            resolve(nil)
        }
    }

    @objc(connect:rejecter:)
    func connect(_ resolve: @escaping RCTPromiseResolveBlock,
                 rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do {
                try await client.connect()
                resolve(nil)
            } catch {
                rejectKit(reject, "CONNECT_ERROR", error)
            }
        }
    }

    @objc(logout:rejecter:)
    func logout(_ resolve: @escaping RCTPromiseResolveBlock,
                rejecter reject: @escaping RCTPromiseRejectBlock) {
        authenticate(resolve, reject, "LOGOUT_ERROR") {
            await ObscuraSession.shared.waitForRestore()
            if let c = ObscuraSession.shared.client { try await c.logout() }
            await ObscuraSession.shared.discardClient()
            return nil
        }
    }

    @objc(wipeDevice:rejecter:)
    func wipeDevice(_ resolve: @escaping RCTPromiseResolveBlock,
                    rejecter reject: @escaping RCTPromiseRejectBlock) {
        authenticate(resolve, reject, "WIPE_ERROR") {
            try await self.client.wipeDevice()
            await ObscuraSession.shared.discardClient()
            return nil
        }
    }

    @objc(getConnectionState:rejecter:)
    func getConnectionState(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            await ObscuraSession.shared.waitForRestore()
            resolve(ObscuraSession.shared.client?.connectionState().jsValue ?? "disconnected")
        }
    }

    @objc(getAuthState:rejecter:)
    func getAuthState(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            await ObscuraSession.shared.waitForRestore()
            resolve(ObscuraSession.shared.client?.authState().jsValue ?? "loggedOut")
        }
    }

    @objc(getUserId:rejecter:)
    func getUserId(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            await ObscuraSession.shared.waitForRestore()
            resolve(ObscuraSession.shared.client?.userId())
        }
    }

    @objc(getUsername:rejecter:)
    func getUsername(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            await ObscuraSession.shared.waitForRestore()
            resolve(ObscuraSession.shared.client?.username())
        }
    }

    @objc(getDeviceId:rejecter:)
    func getDeviceId(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            await ObscuraSession.shared.waitForRestore()
            resolve(ObscuraSession.shared.client?.deviceId())
        }
    }

    @objc(isPrimary:rejecter:)
    func isPrimary(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            await ObscuraSession.shared.waitForRestore()
            do { resolve(try await ObscuraSession.shared.client?.isPrimary() ?? false) }
            catch { rejectKit(reject, "IS_PRIMARY_ERROR", error) }
        }
    }
}

// MARK: - Devices

extension ObscuraBridge {

    @objc(linkCodeDeviceName:resolver:rejecter:)
    func linkCodeDeviceName(_ code: String,
                            resolver resolve: @escaping RCTPromiseResolveBlock,
                            rejecter reject: @escaping RCTPromiseRejectBlock) {
        do { resolve(try ObscuraCore.linkCodeDeviceName(code: code)) }
        catch { rejectKit(reject, "LINK_CODE_ERROR", error) }
    }

    @objc(approveLink:resolver:rejecter:)
    func approveLink(_ code: String,
                     resolver resolve: @escaping RCTPromiseResolveBlock,
                     rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do { try await client.approveLink(code: code); resolve(nil) }
            catch { rejectKit(reject, "APPROVE_LINK_ERROR", error) }
        }
    }

    @objc(getDevices:rejecter:)
    func getDevices(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do {
                resolve(try await client.devices().map {
                    ["deviceId": $0.deviceId, "name": $0.name as Any, "isPrimary": $0.isPrimary,
                     "isThisDevice": $0.isThisDevice]
                })
            } catch {
                rejectKit(reject, "GET_DEVICES_ERROR", error)
            }
        }
    }

    /// Unlinking this device wipes it, so the host releases the client as `wipeDevice` does.
    @objc(unlinkDevice:resolver:rejecter:)
    func unlinkDevice(_ deviceId: String,
                      resolver resolve: @escaping RCTPromiseResolveBlock,
                      rejecter reject: @escaping RCTPromiseRejectBlock) {
        authenticate(resolve, reject, "UNLINK_ERROR") {
            let c = try await self.client
            let isThisDevice = c.deviceId() == deviceId
            try await c.unlinkDevice(deviceId: deviceId)
            if isThisDevice { await ObscuraSession.shared.discardClient() }
            return nil
        }
    }
}

// MARK: - Friends

extension ObscuraBridge {

    /// Forget a friend: the friendship and their devices. Nothing is sent to them.
    @objc(removeFriend:resolver:rejecter:)
    func removeFriend(_ userId: String,
                      resolver resolve: @escaping RCTPromiseResolveBlock,
                      rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do {
                try await client.removeFriend(userId: userId)
                resolve(nil)
            } catch {
                rejectKit(reject, "REMOVE_FRIEND_ERROR", error)
            }
        }
    }

    @objc(acceptFriend:resolver:rejecter:)
    func acceptFriend(_ userId: String,
                      resolver resolve: @escaping RCTPromiseResolveBlock,
                      rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do {
                try await client.acceptFriend(userId: userId)
                resolve(nil)
            } catch {
                rejectKit(reject, "ACCEPT_ERROR", error)
            }
        }
    }

    @objc(getFriendCode:rejecter:)
    func getFriendCode(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do { resolve(try await client.friendCode()) }
            catch { rejectKit(reject, "FRIEND_CODE_ERROR", error) }
        }
    }

    @objc(addFriendByCode:resolver:rejecter:)
    func addFriendByCode(_ code: String,
                         resolver resolve: @escaping RCTPromiseResolveBlock,
                         rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do { try await client.addFriendByCode(code: code); resolve(nil) }
            catch { rejectKit(reject, "ADD_FRIEND_ERROR", error) }
        }
    }

    @objc(getFriends:rejecter:)
    func getFriends(_ resolve: @escaping RCTPromiseResolveBlock,
                    rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do {
                let all = try await ObscuraSession.shared.client?.getFriends() ?? []
                resolve(all.map { ObscuraBridge.friendDict($0) })
            } catch {
                rejectKit(reject, "GET_FRIENDS_ERROR", error)
            }
        }
    }
}

// MARK: - Safety numbers

extension ObscuraBridge {

    @objc(getSafetyNumber:resolver:rejecter:)
    func getSafetyNumber(_ userId: String,
                         resolver resolve: @escaping RCTPromiseResolveBlock,
                         rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do { resolve(try await client.safetyNumber(userId: userId)) }
            catch { rejectKit(reject, "SAFETY_NUMBER_ERROR", error) }
        }
    }

    @objc(markVerified:resolver:rejecter:)
    func markVerified(_ userId: String,
                      resolver resolve: @escaping RCTPromiseResolveBlock,
                      rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do { try await client.markVerified(userId: userId); resolve(nil) }
            catch { rejectKit(reject, "VERIFY_ERROR", error) }
        }
    }

    @objc(clearVerified:resolver:rejecter:)
    func clearVerified(_ userId: String,
                       resolver resolve: @escaping RCTPromiseResolveBlock,
                       rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do { try await client.clearVerified(userId: userId); resolve(nil) }
            catch { rejectKit(reject, "VERIFY_ERROR", error) }
        }
    }

    @objc(acknowledgeIdentityChange:resolver:rejecter:)
    func acknowledgeIdentityChange(_ userId: String,
                                   resolver resolve: @escaping RCTPromiseResolveBlock,
                                   rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do { try await client.acknowledgeIdentityChange(userId: userId); resolve(nil) }
            catch { rejectKit(reject, "ACKNOWLEDGE_ERROR", error) }
        }
    }
}

// MARK: - Core data surface

extension ObscuraBridge {

    @objc(getMessages:rejecter:)
    func getMessages(_ resolve: @escaping RCTPromiseResolveBlock,
                     rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do {
                let items = try await client.getMessages()
                resolve(items.map(ObscuraBridge.conversationItemDict))
            } catch {
                rejectKit(reject, "GET_MESSAGES_ERROR", error)
            }
        }
    }

    @objc(sendMessage:content:resolver:rejecter:)
    func sendMessage(_ peerUserId: String, content: String,
                     resolver resolve: @escaping RCTPromiseResolveBlock,
                     rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do {
                resolve(try await client.sendMessage(peerUserId: peerUserId, content: content))
            } catch {
                rejectKit(reject, "SEND_MESSAGE_ERROR", error)
            }
        }
    }

    @objc(markSeen:resolver:rejecter:)
    func markSeen(_ entryId: String,
                  resolver resolve: @escaping RCTPromiseResolveBlock,
                  rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do {
                try await client.markSeen(entryId: entryId)
                resolve(nil)
            } catch {
                rejectKit(reject, "MARK_SEEN_ERROR", error)
            }
        }
    }

    @objc(getStories:rejecter:)
    func getStories(_ resolve: @escaping RCTPromiseResolveBlock,
                    rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do {
                let items = try await client.getStories()
                resolve(items.map(ObscuraBridge.storyItemDict))
            } catch {
                rejectKit(reject, "GET_STORIES_ERROR", error)
            }
        }
    }

    @objc(getProfiles:rejecter:)
    func getProfiles(_ resolve: @escaping RCTPromiseResolveBlock,
                     rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do {
                let items = try await client.getProfiles()
                resolve(items.map(ObscuraBridge.profileItemDict))
            } catch {
                rejectKit(reject, "GET_PROFILES_ERROR", error)
            }
        }
    }

    @objc(updateProfile:bio:resolver:rejecter:)
    func updateProfile(_ displayName: String, bio: String,
                       resolver resolve: @escaping RCTPromiseResolveBlock,
                       rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do {
                try await client.updateProfile(displayName: displayName, bio: bio)
                resolve(nil)
            } catch {
                rejectKit(reject, "UPDATE_PROFILE_ERROR", error)
            }
        }
    }

    @objc(flushOutbox:rejecter:)
    func flushOutbox(_ resolve: @escaping RCTPromiseResolveBlock,
                     rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do {
                resolve(try await client.flushOutbox())
            } catch {
                rejectKit(reject, "FLUSH_OUTBOX_ERROR", error)
            }
        }
    }

    @objc(sweepExpired:rejecter:)
    func sweepExpired(_ resolve: @escaping RCTPromiseResolveBlock,
                      rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do {
                let touched = try await client.sweepExpired()
                resolve(touched.map(\.jsValue))
            } catch {
                rejectKit(reject, "SWEEP_EXPIRED_ERROR", error)
            }
        }
    }

    static func attachmentDict(_ att: AttachmentRef) -> [String: Any] {
        [
            "id": att.id,
            "mediaType": att.mediaType.jsValue,
        ]
    }

    static func conversationItemDict(_ item: ConversationItem) -> [String: Any] {
        switch item.content {
        case let .pix(attachment, caption, captionMeta, displayDuration):
            return [
                "id": item.id,
                "peerUserId": item.peerUserId,
                "kind": "pix",
                "authorUserId": item.authorUserId,
                "sentAt": Double(item.sentAt),
                "viewedAt": item.viewedAt.map { Double($0) } as Any,
                "content": "",
                "attachment": attachmentDict(attachment),
                "caption": caption as Any,
                "captionMeta": captionMeta as Any,
                "displayDuration": displayDuration,
            ]
        case let .message(text):
            return [
                "id": item.id,
                "peerUserId": item.peerUserId,
                "kind": "message",
                "authorUserId": item.authorUserId,
                "sentAt": Double(item.sentAt),
                "viewedAt": item.viewedAt.map { Double($0) } as Any,
                "content": text,
            ]
        }
    }

    static func storyItemDict(_ item: StoryItem) -> [String: Any] {
        [
            "id": item.id,
            "authorUserId": item.authorUserId,
            "sentAt": Double(item.sentAt),
            "content": item.content,
            "attachment": item.attachment.map(attachmentDict) as Any,
            "captionMeta": item.captionMeta as Any,
        ]
    }

    static func profileItemDict(_ item: ProfileItem) -> [String: Any] {
        [
            "userId": item.userId,
            "authorDeviceId": item.authorDeviceId,
            "updatedAt": Double(item.updatedAt),
            "displayName": item.displayName,
            "bio": item.bio,
        ]
    }
}

// MARK: - Typing signals

extension ObscuraBridge {

    @objc(sendTyping:resolver:rejecter:)
    func sendTyping(_ peerUserId: String,
                    resolver resolve: @escaping RCTPromiseResolveBlock,
                    rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do {
                try await client.sendTyping(peerUserId: peerUserId, state: .started)
                resolve(nil)
            } catch {
                rejectKit(reject, "TYPING_ERROR", error)
            }
        }
    }

    @objc(stopTyping:resolver:rejecter:)
    func stopTyping(_ peerUserId: String,
                    resolver resolve: @escaping RCTPromiseResolveBlock,
                    rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do {
                try await client.sendTyping(peerUserId: peerUserId, state: .stopped)
                resolve(nil)
            } catch {
                rejectKit(reject, "STOP_TYPING_ERROR", error)
            }
        }
    }

    @objc(observeTyping:resolver:rejecter:)
    func observeTyping(_ peerUserId: String,
                       resolver resolve: @escaping RCTPromiseResolveBlock,
                       rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do {
                try await client.observePeerTyping(peerUserId: peerUserId)
                resolve(nil)
            } catch {
                rejectKit(reject, "OBSERVE_TYPING_ERROR", error)
            }
        }
    }

    @objc(stopObservingTyping:resolver:rejecter:)
    func stopObservingTyping(_ peerUserId: String,
                             resolver resolve: RCTPromiseResolveBlock,
                             rejecter reject: RCTPromiseRejectBlock) {
        ObscuraSession.shared.client?.stopObservingPeerTyping(peerUserId: peerUserId)
        resolve(nil)
    }
}

// MARK: - Attachments
//
// Bytes and key material never cross the bridge: the core uploads from a file path and keeps the
// keys, and download decrypts an entry's attachment to a cache file and returns its path. Mirrors
// ObscuraBridgeModule.kt.

extension ObscuraBridge {

    @objc(sendCapture:resolver:rejecter:)
    func sendCapture(_ capture: NSDictionary,
                     resolver resolve: @escaping RCTPromiseResolveBlock,
                     rejecter reject: @escaping RCTPromiseRejectBlock) {
        let path = capture["path"] as? String ?? ""
        guard let fileURL = ObscuraBridge.confinedAppFileURL(path) else {
            reject("SEND_CAPTURE_ERROR", "File path is outside allowed app directories", nil)
            return
        }
        let mediaType = MediaType(wire: capture["mediaType"] as? String)
        let caption = capture["caption"] as? String ?? ""
        let captionMeta = capture["captionMeta"] as? String
        let displayDuration = (capture["displayDuration"] as? NSNumber)?.int32Value ?? 0
        let recipients = capture["recipientUserIds"] as? [String] ?? []
        let toStory = (capture["toStory"] as? NSNumber)?.boolValue ?? false
        Task {
            do {
                let result = try await client.sendCapture(
                    filePath: fileURL.path, mediaType: mediaType, caption: caption, captionMeta: captionMeta,
                    displayDuration: displayDuration, peerUserIds: recipients, toStory: toStory
                )
                resolve([
                    "undeliveredUserIds": result.undeliveredPeerUserIds,
                    "storyUndelivered": result.storyUndelivered,
                ])
            } catch {
                rejectKit(reject, "SEND_CAPTURE_ERROR", error)
            }
        }
    }

    @objc(downloadAttachment:resolver:rejecter:)
    func downloadAttachment(_ entryId: String,
                            resolver resolve: @escaping RCTPromiseResolveBlock,
                            rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do {
                resolve(try await client.downloadAttachmentToCache(entryId: entryId))
            } catch {
                rejectKit(reject, "DOWNLOAD_ERROR", error)
            }
        }
    }
}

// MARK: - Image processing — pure native, path-in/path-out

extension ObscuraBridge {

    nonisolated private static func posixRealpath(_ path: String) -> String? {
        guard let resolved = realpath(path, nil) else { return nil }
        defer { free(resolved) }
        return String(cString: resolved)
    }

    /// Canonicalize an absolute file path using POSIX `realpath` on the deepest
    /// existing ancestor, then safely normalizing and re-appending any non-existent
    /// trailing components. Unlike `URL.resolvingSymlinksInPath()`, POSIX `realpath`
    /// consistently preserves `/private` for both existing roots and non-existent
    /// descendants.
    nonisolated private static func canonicalFilePath(_ rawPath: String) -> String? {
        let trimmed = rawPath.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.hasPrefix("/"), !trimmed.contains("\0") else {
            return nil
        }

        let rawComponents = trimmed.split(separator: "/").compactMap { segment -> String? in
            let s = String(segment)
            return s == "." ? nil : s
        }

        var splitIndex = rawComponents.count
        var resolvedAncestor: String?
        while splitIndex >= 0 {
            let candidate = splitIndex == 0
                ? "/"
                : "/" + rawComponents[0..<splitIndex].joined(separator: "/")
            if let resolved = posixRealpath(candidate) {
                resolvedAncestor = resolved
                break
            }
            if splitIndex == 0 { break }
            splitIndex -= 1
        }

        guard let ancestor = resolvedAncestor else { return nil }
        if splitIndex == rawComponents.count {
            return ancestor
        }

        var resolvedComponents = ancestor.split(separator: "/").map(String.init)
        var traversedUp = false
        for component in rawComponents[splitIndex...] {
            if component == ".." {
                if !resolvedComponents.isEmpty {
                    resolvedComponents.removeLast()
                }
                traversedUp = true
            } else {
                resolvedComponents.append(component)
                if traversedUp {
                    let candidate = "/" + resolvedComponents.joined(separator: "/")
                    if let resolved = posixRealpath(candidate) {
                        resolvedComponents = resolved.split(separator: "/").map(String.init)
                    }
                }
            }
        }

        return resolvedComponents.isEmpty ? "/" : "/" + resolvedComponents.joined(separator: "/")
    }

    nonisolated private static func allowedFileRoots() -> [String] {
        let fm = FileManager.default
        let candidates: [URL?] = [
            fm.urls(for: .cachesDirectory, in: .userDomainMask).first,
            fm.temporaryDirectory,
            fm.urls(for: .applicationSupportDirectory, in: .userDomainMask).first,
            SharedContainer.containerURL,
        ]
        return candidates.compactMap { url in
            guard let url, let path = canonicalFilePath(url.path), path != "/" else { return nil }
            return path.hasSuffix("/") ? path : path + "/"
        }
    }

    /// Confine bridge file operations to canonicalized app-owned directories so JS
    /// cannot read, resize, or delete arbitrary paths outside the app sandbox.
    /// Rejects blank, relative, root-directory, and out-of-sandbox paths.
    nonisolated private static func confinedAppFileURL(_ rawPath: String) -> URL? {
        guard let resolvedPath = canonicalFilePath(rawPath) else { return nil }
        guard allowedFileRoots().contains(where: { resolvedPath.hasPrefix($0) }) else {
            return nil
        }
        return URL(fileURLWithPath: resolvedPath)
    }

    nonisolated private static func processedCacheDirectory() -> URL {
        FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("processed", isDirectory: true)
    }

    nonisolated private static func outputImageURL() -> URL {
        let dir = processedCacheDirectory()
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir.appendingPathComponent("\(UUID().uuidString).jpg")
    }

    /// Best-effort cleanup of orphaned resized/test images left in `Caches/processed`
    /// after crashes or interrupted sends. Only removes files older than `maxAge`
    /// so active captures are never deleted across bridge reloads.
    nonisolated private static func sweepOrphanedProcessedImages(maxAge: TimeInterval = 3600) {
        let fm = FileManager.default
        let dir = processedCacheDirectory()
        guard let entries = try? fm.contentsOfDirectory(
            at: dir,
            includingPropertiesForKeys: [.contentModificationDateKey, .isRegularFileKey],
            options: [.skipsHiddenFiles]
        ) else {
            return
        }
        let cutoff = Date().addingTimeInterval(-maxAge)
        for url in entries {
            guard let values = try? url.resourceValues(forKeys: [.contentModificationDateKey, .isRegularFileKey]),
                  values.isRegularFile == true,
                  let modified = values.contentModificationDate,
                  modified < cutoff else {
                continue
            }
            try? fm.removeItem(at: url)
        }
    }

    /// Re-encode the image at `srcPath` as JPEG so its largest side is ≤ `maxDim`.
    /// EXIF orientation is baked into the output (ThumbnailWithTransform); peak
    /// memory is bounded by ImageIO's thumbnail decode. Source is untouched.
    @objc(resizeImage:maxDim:quality:resolver:rejecter:)
    func resizeImage(_ srcPath: String, maxDim: NSInteger, quality: NSInteger,
                     resolver resolve: @escaping RCTPromiseResolveBlock,
                     rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard maxDim > 0 else { reject("RESIZE_ERROR", "maxDim must be > 0", nil); return }
        guard let srcURL = ObscuraBridge.confinedAppFileURL(srcPath) else {
            reject("RESIZE_ERROR", "File path is outside allowed app directories", nil)
            return
        }
        let q = max(1, min(100, quality))
        Task.detached {
            guard let src = CGImageSourceCreateWithURL(srcURL as CFURL, nil) else {
                reject("RESIZE_ERROR", "cannot read image at \(srcPath)", nil); return
            }
            let opts: [CFString: Any] = [
                kCGImageSourceCreateThumbnailFromImageAlways: true,
                kCGImageSourceThumbnailMaxPixelSize: maxDim,
                kCGImageSourceCreateThumbnailWithTransform: true, // bake EXIF orientation
            ]
            guard let thumb = CGImageSourceCreateThumbnailAtIndex(src, 0, opts as CFDictionary) else {
                reject("RESIZE_ERROR", "resize failed (corrupt or out of memory)", nil); return
            }
            let outURL = ObscuraBridge.outputImageURL()
            guard let dest = CGImageDestinationCreateWithURL(
                outURL as CFURL, UTType.jpeg.identifier as CFString, 1, nil) else {
                reject("RESIZE_ERROR", "cannot create JPEG destination", nil); return
            }
            CGImageDestinationAddImage(dest, thumb, [
                kCGImageDestinationLossyCompressionQuality: Double(q) / 100.0
            ] as CFDictionary)
            guard CGImageDestinationFinalize(dest) else {
                reject("RESIZE_ERROR", "failed to encode JPEG", nil); return
            }
            resolve(["path": outURL.path, "width": thumb.width, "height": thumb.height])
        }
    }

    /// Generate a simple test image (emulator / no-camera fallback in CameraScreen).
    @objc(writeTestImage:height:resolver:rejecter:)
    func writeTestImage(_ width: NSInteger, height: NSInteger,
                        resolver resolve: @escaping RCTPromiseResolveBlock,
                        rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard width > 0, height > 0, width <= 8192, height <= 8192 else {
            reject("TEST_IMAGE_ERROR", "invalid dimensions", nil); return
        }
        let size = CGSize(width: width, height: height)
        let img = UIGraphicsImageRenderer(size: size).image { ctx in
            UIColor.systemIndigo.setFill()
            ctx.fill(CGRect(origin: .zero, size: size))
            UIColor.white.setStroke()
            let path = UIBezierPath()
            path.move(to: .zero)
            path.addLine(to: CGPoint(x: size.width, y: size.height))
            path.lineWidth = 4
            path.stroke()
        }
        guard let data = img.jpegData(compressionQuality: 0.9) else {
            reject("TEST_IMAGE_ERROR", "failed to encode test image", nil); return
        }
        let outURL = ObscuraBridge.outputImageURL()
        do {
            try data.write(to: outURL, options: .atomic)
            resolve(["path": outURL.path, "width": width, "height": height])
        } catch {
            rejectKit(reject, "TEST_IMAGE_ERROR", error)
        }
    }
}

// MARK: - Misc

extension ObscuraBridge {

    @objc(setClipboard:resolver:rejecter:)
    func setClipboard(_ text: String,
                      resolver resolve: RCTPromiseResolveBlock, rejecter reject: RCTPromiseRejectBlock) {
        UIPasteboard.general.string = text
        resolve(nil)
    }

    /// Best-effort delete — a missing file inside an allowed app directory
    /// resolves (does not reject), per BRIDGE.md. Paths outside allowed roots
    /// are rejected.
    @objc(deleteFile:resolver:rejecter:)
    func deleteFile(_ path: String,
                    resolver resolve: RCTPromiseResolveBlock,
                    rejecter reject: @escaping RCTPromiseRejectBlock) {
        guard let fileURL = ObscuraBridge.confinedAppFileURL(path) else {
            reject("DELETE_FAILED", "File path is outside allowed app directories", nil)
            return
        }
        var isDir: ObjCBool = false
        if FileManager.default.fileExists(atPath: fileURL.path, isDirectory: &isDir) {
            if isDir.boolValue {
                reject("DELETE_FAILED", "Cannot delete directory", nil)
                return
            }
            do {
                try FileManager.default.removeItem(at: fileURL)
            } catch CocoaError.fileNoSuchFile {
                // Concurrent delete; treat as already gone.
            } catch {
                rejectKit(reject, "DELETE_FAILED", error)
                return
            }
        }
        resolve(nil)
    }

    /// Spin up the audio HAL ahead of recording. Cold `AVAudioSession` activation
    /// costs ~1.4s (it negotiates the category + powers the mic hardware); doing
    /// it once when the camera screen appears makes VisionCamera's per-record
    /// activation effectively instant. Idempotent + cheap to call repeatedly.
    @objc(prewarmAudioSession:rejecter:)
    func prewarmAudioSession(_ resolve: @escaping RCTPromiseResolveBlock,
                             rejecter reject: @escaping RCTPromiseRejectBlock) {
        DispatchQueue.global(qos: .userInitiated).async {
            do {
                let session = AVAudioSession.sharedInstance()
                try session.setCategory(.playAndRecord, mode: .videoRecording,
                                         options: [.defaultToSpeaker, .allowBluetooth])
                try session.setActive(true)
                resolve(nil)
            } catch {
                self.rejectKit(reject, "PREWARM_ERROR", error)
            }
        }
    }
}

// MARK: - Push permission + core token registration
//
// Permission requests and core token registration are implemented. APNs/FCM
// token delivery is not wired to `pushTokenReceived`, so iOS push is not active.

extension ObscuraBridge {

    @objc(requestPushPermission:rejecter:)
    func requestPushPermission(_ resolve: @escaping RCTPromiseResolveBlock,
                               rejecter reject: @escaping RCTPromiseRejectBlock) {
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .badge, .sound]) { granted, error in
            if let error = error {
                self.rejectKit(reject, "PUSH_PERMISSION_ERROR", error); return
            }
            // Only request an APNs token after notification permission is granted.
            if granted {
                DispatchQueue.main.async { UIApplication.shared.registerForRemoteNotifications() }
            }
            resolve(granted)
        }
    }

    @objc(registerPushToken:resolver:rejecter:)
    func registerPushToken(_ token: String,
                           resolver resolve: @escaping RCTPromiseResolveBlock,
                           rejecter reject: @escaping RCTPromiseRejectBlock) {
        Task {
            do { try await client.registerPushToken(token: token); resolve(nil) }
            catch { rejectKit(reject, "REGISTER_TOKEN_ERROR", error) }
        }
    }
}

// MARK: - Deep linking + debug log
//
// appStateChanged is already wired in init() via ObscuraSession.onAppStateChanged.
// Cold-start deep links arrive via getLaunchIntent (consume-once); warm-start taps
// via the launchedFrom event. Notification callbacks are not wired, so
// getLaunchIntent currently returns nil.

extension ObscuraBridge {

    /// Returns the cold-start deep-link target once, then nil. Called once on mount.
    @objc(getLaunchIntent:rejecter:)
    func getLaunchIntent(_ resolve: RCTPromiseResolveBlock, rejecter reject: RCTPromiseRejectBlock) {
        if let screen = ObscuraBridge.pendingLaunchScreen {
            ObscuraBridge.pendingLaunchScreen = nil
            resolve(["screen": screen])
        } else {
            resolve(nil)
        }
    }

    @objc(getDebugLog:rejecter:)
    func getDebugLog(_ resolve: RCTPromiseResolveBlock, rejecter reject: RCTPromiseRejectBlock) {
        resolve(ObscuraSession.shared.client?.getDebugLog() ?? [])
    }

    /// Called from AppDelegate when a warm-start deep link arrives (notification
    /// tapped while running). Cold starts use `getLaunchIntent` instead.
    static func deliverLaunchedFrom(_ screen: String) {
        shared?.emit(.launchedFrom, ["screen": screen])
    }
}
