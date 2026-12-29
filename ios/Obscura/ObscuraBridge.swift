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

private extension DeliveryStatus {
    var jsValue: String {
        switch self {
        case .sending: return "sending"
        case .sent: return "sent"
        case .failed: return "failed"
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
        ObscuraSession.shared.onDeliveryChangedCallback = { [weak self] model in
            self?.emit(.deliveryChanged, ["model": model.jsValue])
        }
        ObscuraSession.shared.onPeerTypingChangedCallback = { [weak self] peerUserId, isTyping in
            self?.emit(.typingChanged, ["peerUserId": peerUserId, "typing": isTyping])
        }
        ObscuraSession.shared.onPushTokenReceived = { [weak self] token in
            self?.emit(.pushTokenReceived, ["token": token])
        }
        ObscuraSession.shared.onLaunchedFrom = { [weak self] screen in
            guard let self, self.hasListeners else { return }
            _ = ObscuraSession.shared.consumeLaunchIntent()
            self.emit(.launchedFrom, ["screen": screen])
        }
        // Re-subscribe when the live client is swapped (login/register/restore).
        ObscuraSession.shared.onClientReplaced = { [weak self] client in
            self?.bindEvents(client)
        }
        bindEvents(ObscuraSession.shared.client)
        if !ObscuraBridge.didSweepProcessedCache {
            ObscuraBridge.didSweepProcessedCache = true
            let processedDir = ObscuraBridge.processedCacheDirectory().path
            Task.detached(priority: .utility) {
                ObscuraCore.sweepProcessedCache(processedDir: processedDir, maxAgeSecs: 3600)
            }
        }
    }

    @objc nonisolated override static func requiresMainQueueSetup() -> Bool { true }
    @objc override var methodQueue: DispatchQueue! { .main }

    /// Single named stream; payloads are discriminated by `type`.
    override func supportedEvents() -> [String]! { ["ObscuraEvent"] }

    override func startObserving() {
        hasListeners = true
        if let token = ObscuraSession.shared.pendingPushToken {
            emit(.pushTokenReceived, ["token": token])
        }
    }
    override func stopObserving() { hasListeners = false }

    // MARK: - Emission

    /// Matches the event union in `src/native/ObscuraModule.ts`.
    private enum BridgeEvent: String {
        case connectionChanged, authStateChanged, appStateChanged
        case launchedFrom, friendsChanged, identityChanged, messageReceived, deliveryChanged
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
    nonisolated static func rejectKit(_ reject: @escaping RCTPromiseRejectBlock, _ fallbackCode: String, _ error: Error) {
        if let err = error as? ObscuraError {
            reject(errorCode(err: err), errorMessage(err: err), err)
        } else {
            reject(fallbackCode, error.localizedDescription, error)
        }
    }

    nonisolated func rejectKit(_ reject: @escaping RCTPromiseRejectBlock, _ fallbackCode: String, _ error: Error) {
        Self.rejectKit(reject, fallbackCode, error)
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

    /// Run `operation` on the main actor and settle the promise with its result,
    /// rejecting through `rejectKit` with `fallbackCode` if it throws.
    /// Mirrors Android's `Promise.settle`.
    @discardableResult
    private func settle(_ resolve: @escaping RCTPromiseResolveBlock,
                        _ reject: @escaping RCTPromiseRejectBlock,
                        fallbackCode: String,
                        _ operation: @escaping @MainActor () async throws -> Any?) -> Task<Void, Never> {
        Task {
            do { resolve(try await operation()) }
            catch where Task.isCancelled { reject("CANCELLED", "Cancelled", error) }
            catch { rejectKit(reject, fallbackCode, error) }
        }
    }

    @discardableResult
    private func authenticate(_ resolve: @escaping RCTPromiseResolveBlock,
                              _ reject: @escaping RCTPromiseRejectBlock,
                              _ code: String,
                              _ operation: @escaping @MainActor () async throws -> Any?) -> Task<Void, Never>? {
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
        settle(resolve, reject, fallbackCode: "CANCEL_LINK_ERROR") {
            await ObscuraSession.shared.client?.cancelLink()
            await task?.value
            return nil
        }
    }

    @objc(connect:rejecter:)
    func connect(_ resolve: @escaping RCTPromiseResolveBlock,
                 rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "CONNECT_ERROR") {
            try await self.client.connect()
            return nil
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
        settle(resolve, reject, fallbackCode: "GET_CONNECTION_STATE_ERROR") {
            await ObscuraSession.shared.waitForRestore()
            return ObscuraSession.shared.client?.connectionState().jsValue ?? "disconnected"
        }
    }

    @objc(getAuthState:rejecter:)
    func getAuthState(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "GET_AUTH_STATE_ERROR") {
            await ObscuraSession.shared.waitForRestore()
            return ObscuraSession.shared.client?.authState().jsValue ?? "loggedOut"
        }
    }

    @objc(getUserId:rejecter:)
    func getUserId(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "GET_USER_ID_ERROR") {
            await ObscuraSession.shared.waitForRestore()
            return ObscuraSession.shared.client?.userId()
        }
    }

    @objc(getUsername:rejecter:)
    func getUsername(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "GET_USERNAME_ERROR") {
            await ObscuraSession.shared.waitForRestore()
            return ObscuraSession.shared.client?.username()
        }
    }

    @objc(getDeviceId:rejecter:)
    func getDeviceId(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "GET_DEVICE_ID_ERROR") {
            await ObscuraSession.shared.waitForRestore()
            return ObscuraSession.shared.client?.deviceId()
        }
    }

    @objc(isPrimary:rejecter:)
    func isPrimary(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "IS_PRIMARY_ERROR") {
            await ObscuraSession.shared.waitForRestore()
            return try await ObscuraSession.shared.client?.isPrimary() ?? false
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
        settle(resolve, reject, fallbackCode: "APPROVE_LINK_ERROR") {
            try await self.client.approveLink(code: code)
            return nil
        }
    }

    @objc(getDevices:rejecter:)
    func getDevices(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "GET_DEVICES_ERROR") {
            try await self.client.devices().map {
                ["deviceId": $0.deviceId, "name": $0.name as Any, "isPrimary": $0.isPrimary,
                 "isThisDevice": $0.isThisDevice] as [String: Any]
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
        settle(resolve, reject, fallbackCode: "REMOVE_FRIEND_ERROR") {
            try await self.client.removeFriend(userId: userId)
            return nil
        }
    }

    @objc(acceptFriend:resolver:rejecter:)
    func acceptFriend(_ userId: String,
                      resolver resolve: @escaping RCTPromiseResolveBlock,
                      rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "ACCEPT_ERROR") {
            try await self.client.acceptFriend(userId: userId)
            return nil
        }
    }

    @objc(getFriendCode:rejecter:)
    func getFriendCode(_ resolve: @escaping RCTPromiseResolveBlock, rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "FRIEND_CODE_ERROR") {
            try await self.client.friendCode()
        }
    }

    @objc(addFriendByCode:resolver:rejecter:)
    func addFriendByCode(_ code: String,
                         resolver resolve: @escaping RCTPromiseResolveBlock,
                         rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "ADD_FRIEND_ERROR") {
            try await self.client.addFriendByCode(code: code)
            return nil
        }
    }

    @objc(getFriends:rejecter:)
    func getFriends(_ resolve: @escaping RCTPromiseResolveBlock,
                    rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "GET_FRIENDS_ERROR") {
            await ObscuraSession.shared.waitForRestore()
            let all = try await ObscuraSession.shared.client?.getFriends() ?? []
            return all.map { ObscuraBridge.friendDict($0) }
        }
    }
}

// MARK: - Safety numbers

extension ObscuraBridge {

    @objc(getSafetyNumber:resolver:rejecter:)
    func getSafetyNumber(_ userId: String,
                         resolver resolve: @escaping RCTPromiseResolveBlock,
                         rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "SAFETY_NUMBER_ERROR") {
            try await self.client.safetyNumber(userId: userId)
        }
    }

    @objc(markVerified:resolver:rejecter:)
    func markVerified(_ userId: String,
                      resolver resolve: @escaping RCTPromiseResolveBlock,
                      rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "VERIFY_ERROR") {
            try await self.client.markVerified(userId: userId)
            return nil
        }
    }

    @objc(clearVerified:resolver:rejecter:)
    func clearVerified(_ userId: String,
                       resolver resolve: @escaping RCTPromiseResolveBlock,
                       rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "VERIFY_ERROR") {
            try await self.client.clearVerified(userId: userId)
            return nil
        }
    }

    @objc(acknowledgeIdentityChange:resolver:rejecter:)
    func acknowledgeIdentityChange(_ userId: String,
                                   resolver resolve: @escaping RCTPromiseResolveBlock,
                                   rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "ACKNOWLEDGE_ERROR") {
            try await self.client.acknowledgeIdentityChange(userId: userId)
            return nil
        }
    }
}

// MARK: - Core data surface

extension ObscuraBridge {

    @objc(getMessages:rejecter:)
    func getMessages(_ resolve: @escaping RCTPromiseResolveBlock,
                     rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "GET_MESSAGES_ERROR") {
            let items = try await self.client.getMessages()
            return items.map(ObscuraBridge.conversationItemDict)
        }
    }

    @objc(sendMessage:content:resolver:rejecter:)
    func sendMessage(_ peerUserId: String, content: String,
                     resolver resolve: @escaping RCTPromiseResolveBlock,
                     rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "SEND_MESSAGE_ERROR") {
            String(try await self.client.sendMessage(peerUserId: peerUserId, content: content))
        }
    }

    @objc(markSeen:resolver:rejecter:)
    func markSeen(_ entryId: String,
                  resolver resolve: @escaping RCTPromiseResolveBlock,
                  rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "MARK_SEEN_ERROR") {
            try await self.client.markSeen(entryId: ObscuraBridge.localId(entryId))
            return nil
        }
    }

    @objc(getStories:rejecter:)
    func getStories(_ resolve: @escaping RCTPromiseResolveBlock,
                    rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "GET_STORIES_ERROR") {
            let items = try await self.client.getStories()
            return items.map(ObscuraBridge.storyItemDict)
        }
    }

    @objc(getProfiles:rejecter:)
    func getProfiles(_ resolve: @escaping RCTPromiseResolveBlock,
                     rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "GET_PROFILES_ERROR") {
            let items = try await self.client.getProfiles()
            return items.map(ObscuraBridge.profileItemDict)
        }
    }

    @objc(updateProfile:bio:resolver:rejecter:)
    func updateProfile(_ displayName: String, bio: String,
                       resolver resolve: @escaping RCTPromiseResolveBlock,
                       rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "UPDATE_PROFILE_ERROR") {
            try await self.client.updateProfile(displayName: displayName, bio: bio)
            return nil
        }
    }

    @objc(sweepExpired:rejecter:)
    func sweepExpired(_ resolve: @escaping RCTPromiseResolveBlock,
                      rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "SWEEP_EXPIRED_ERROR") {
            let touched = try await self.client.sweepExpired()
            return touched.map(\.jsValue)
        }
    }

    /// JS holds local ids as strings, since its numbers cannot represent every Int64.
    static func localId(_ id: String) throws -> Int64 {
        guard let id = Int64(id) else { throw ObscuraError.InvalidArgument(reason: "Invalid entry id") }
        return id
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
                "id": String(item.id),
                "peerUserId": item.peerUserId,
                "kind": "pix",
                "authorUserId": item.authorUserId,
                "sentAt": Double(item.sentAt),
                "viewedAt": item.viewedAt.map { Double($0) } as Any,
                "delivery": item.delivery?.jsValue as Any,
                "content": "",
                "attachment": attachmentDict(attachment),
                "caption": caption as Any,
                "captionMeta": captionMeta as Any,
                "displayDuration": displayDuration,
            ]
        case let .message(text):
            return [
                "id": String(item.id),
                "peerUserId": item.peerUserId,
                "kind": "message",
                "authorUserId": item.authorUserId,
                "sentAt": Double(item.sentAt),
                "viewedAt": item.viewedAt.map { Double($0) } as Any,
                "delivery": item.delivery?.jsValue as Any,
                "content": text,
            ]
        }
    }

    static func storyItemDict(_ item: StoryItem) -> [String: Any] {
        [
            "id": String(item.id),
            "authorUserId": item.authorUserId,
            "sentAt": Double(item.sentAt),
            "content": item.content,
            "attachment": item.attachment.map(attachmentDict) as Any,
            "captionMeta": item.captionMeta as Any,
            "delivery": item.delivery?.jsValue as Any,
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
        settle(resolve, reject, fallbackCode: "TYPING_ERROR") {
            try await self.client.sendTyping(peerUserId: peerUserId, state: .started)
            return nil
        }
    }

    @objc(stopTyping:resolver:rejecter:)
    func stopTyping(_ peerUserId: String,
                    resolver resolve: @escaping RCTPromiseResolveBlock,
                    rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "STOP_TYPING_ERROR") {
            try await self.client.sendTyping(peerUserId: peerUserId, state: .stopped)
            return nil
        }
    }

    @objc(observeTyping:resolver:rejecter:)
    func observeTyping(_ peerUserId: String,
                       resolver resolve: @escaping RCTPromiseResolveBlock,
                       rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "OBSERVE_TYPING_ERROR") {
            try await self.client.observePeerTyping(peerUserId: peerUserId)
            return nil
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
        settle(resolve, reject, fallbackCode: "SEND_CAPTURE_ERROR") {
            try await self.client.sendCapture(
                filePath: fileURL.path, mediaType: mediaType, caption: caption, captionMeta: captionMeta,
                displayDuration: displayDuration, peerUserIds: recipients, toStory: toStory
            )
            return nil
        }
    }

    @objc(downloadAttachment:resolver:rejecter:)
    func downloadAttachment(_ entryId: String,
                            resolver resolve: @escaping RCTPromiseResolveBlock,
                            rejecter reject: @escaping RCTPromiseRejectBlock) {
        settle(resolve, reject, fallbackCode: "DOWNLOAD_ERROR") {
            try await self.client.downloadAttachmentToCache(entryId: ObscuraBridge.localId(entryId))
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

    private static let prefPrefix = "obscura.pref."

    @objc(getPreference:resolver:rejecter:)
    func getPreference(_ key: String,
                       resolver resolve: RCTPromiseResolveBlock,
                       rejecter reject: RCTPromiseRejectBlock) {
        let trimmed = key.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            reject("INVALID_ARG", "Preference key cannot be blank", nil)
            return
        }
        resolve(UserDefaults.standard.string(forKey: Self.prefPrefix + key))
    }

    @objc(setPreference:value:resolver:rejecter:)
    func setPreference(_ key: String, value: String?,
                       resolver resolve: RCTPromiseResolveBlock,
                       rejecter reject: RCTPromiseRejectBlock) {
        let trimmed = key.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            reject("INVALID_ARG", "Preference key cannot be blank", nil)
            return
        }
        let namespaced = Self.prefPrefix + key
        if let value {
            UserDefaults.standard.set(value, forKey: namespaced)
        } else {
            UserDefaults.standard.removeObject(forKey: namespaced)
        }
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
                                         options: [.defaultToSpeaker, .allowBluetoothHFP])
                try session.setActive(true)
                resolve(nil)
            } catch {
                ObscuraBridge.rejectKit(reject, "PREWARM_ERROR", error)
            }
        }
    }
}

// MARK: - Push permission + core token registration

extension ObscuraBridge {

    @objc(requestPushPermission:rejecter:)
    func requestPushPermission(_ resolve: @escaping RCTPromiseResolveBlock,
                               rejecter reject: @escaping RCTPromiseRejectBlock) {
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .badge, .sound]) { granted, error in
            if let error = error {
                ObscuraBridge.rejectKit(reject, "PUSH_PERMISSION_ERROR", error); return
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
        settle(resolve, reject, fallbackCode: "REGISTER_TOKEN_ERROR") {
            try await self.client.registerPushToken(token: token)
            return nil
        }
    }
}

// MARK: - Deep linking + debug log
//
// appStateChanged is already wired in init() via ObscuraSession.onAppStateChanged.
// Cold-start deep links arrive via getLaunchIntent (consume-once); warm-start taps
// via the launchedFrom event.

extension ObscuraBridge {

    /// Returns the cold-start deep-link target once, then nil. Called once on mount.
    @objc(getLaunchIntent:rejecter:)
    func getLaunchIntent(_ resolve: RCTPromiseResolveBlock, rejecter reject: RCTPromiseRejectBlock) {
        if let screen = ObscuraSession.shared.consumeLaunchIntent() {
            resolve(["screen": screen])
        } else {
            resolve(nil)
        }
    }

    @objc(getDebugLog:rejecter:)
    func getDebugLog(_ resolve: RCTPromiseResolveBlock, rejecter reject: RCTPromiseRejectBlock) {
        resolve(ObscuraSession.shared.client?.getDebugLog() ?? [])
    }
}
