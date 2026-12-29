import Foundation
import ObscuraCore

final class CoreLogger: ObscuraLogger, @unchecked Sendable {
    private let tag: String

    init(tag: String) {
        self.tag = tag
    }

    func log(message: String) { NSLog("[%@] %@", tag, message) }
    func decryptFailed(reason: String) { log(message: "decrypt failed: \(reason)") }
    func ackFailed(reason: String) { log(message: "ack failed: \(reason)") }
    func tokenRefreshFailed(attempt: Int32, reason: String) { log(message: "token refresh failed (\(attempt)): \(reason)") }
    func preKeySyncFailed(reason: String) { log(message: "prekey sync failed: \(reason)") }
    func identityChanged() { log(message: "identity changed for a peer") }
    func sessionEstablishFailed(reason: String) { log(message: "session establish failed: \(reason)") }
    func databaseError(store: String, operation: String, reason: String) { log(message: "db error \(store).\(operation): \(reason)") }
}
