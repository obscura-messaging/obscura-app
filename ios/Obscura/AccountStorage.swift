import Foundation
import ObscuraCore

final class AccountStorage: AccountStorageHost, @unchecked Sendable {
    private static let protection = [
        FileAttributeKey.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication
    ]

    private static var baseDir: URL {
        let root = SharedContainer.containerURL
            ?? FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        return root.appendingPathComponent("ObscuraData")
    }

    private let sweepsStoredAccounts: Bool

    /// Only the app sweeps signed-out accounts, because the extension has no attachment cache to clear.
    init(sweepsStoredAccounts: Bool) {
        self.sweepsStoredAccounts = sweepsStoredAccounts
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
        guard sweepsStoredAccounts else { return [] }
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
