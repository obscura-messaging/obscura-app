import Foundation
import Security
import ObscuraCore

/// The per-user SQLCipher key, kept in the Keychain. A Notification Service Extension can read it
/// only through a shared `accessGroup`.
enum DatabaseSecret {
    private static func query(userId: String, accessGroup: String?) -> [String: Any] {
        var query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: "dev.barrelmaker.obscura.kit.dbsecret",
            kSecAttrAccount as String: "db_key_\(userId)",
        ]
        if let accessGroup { query[kSecAttrAccessGroup as String] = accessGroup }
        return query
    }

    static func getOrCreate(userId: String, accessGroup: String?) throws -> Data {
        let query = query(userId: userId, accessGroup: accessGroup)

        var lookup = query
        lookup[kSecReturnData as String] = true
        var result: AnyObject?
        let found = SecItemCopyMatching(lookup as CFDictionary, &result)
        if found == errSecSuccess, let key = result as? Data, key.count == 32 { return key }
        guard found == errSecSuccess || found == errSecItemNotFound else {
            throw ObscuraError.StorageFailed(reason: "Keychain read OSStatus \(found)")
        }

        var key = Data(count: 32)
        let random = key.withUnsafeMutableBytes { SecRandomCopyBytes(kSecRandomDefault, 32, $0.baseAddress!) }
        guard random == errSecSuccess else {
            throw ObscuraError.StorageFailed(reason: "secure random OSStatus \(random)")
        }

        SecItemDelete(query as CFDictionary)
        var add = query
        add[kSecValueData as String] = key
        add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        let added = SecItemAdd(add as CFDictionary, nil)
        guard added == errSecSuccess else {
            throw ObscuraError.StorageFailed(reason: "Keychain write OSStatus \(added)")
        }
        return key
    }

    static func delete(userId: String, accessGroup: String?) {
        SecItemDelete(query(userId: userId, accessGroup: accessGroup) as CFDictionary)
    }
}
