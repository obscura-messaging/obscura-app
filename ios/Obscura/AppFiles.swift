import Foundation

enum AppFiles {
    private static func posixRealpath(_ path: String) -> String? {
        guard let resolved = realpath(path, nil) else { return nil }
        defer { free(resolved) }
        return String(cString: resolved)
    }

    /// Canonicalize an absolute file path using POSIX `realpath` on the deepest
    /// existing ancestor, then safely normalizing and re-appending any non-existent
    /// trailing components. Unlike `URL.resolvingSymlinksInPath()`, POSIX `realpath`
    /// consistently preserves `/private` for both existing roots and non-existent
    /// descendants.
    private static func canonicalFilePath(_ rawPath: String) -> String? {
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

    private static func allowedFileRoots() -> [String] {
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
    static func confine(_ rawPath: String) -> URL? {
        guard let resolvedPath = canonicalFilePath(rawPath) else { return nil }
        guard allowedFileRoots().contains(where: { resolvedPath.hasPrefix($0) }) else {
            return nil
        }
        return URL(fileURLWithPath: resolvedPath)
    }
}
