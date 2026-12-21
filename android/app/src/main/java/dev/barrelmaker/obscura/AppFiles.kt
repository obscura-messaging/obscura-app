package dev.barrelmaker.obscura

import java.io.File

internal object AppFiles {
    const val PROCESSED_DIR_NAME = "processed"

    /**
     * Canonicalize candidate root directories, dropping missing/unresolvable entries
     * and duplicates.
     */
    fun canonicalRoots(candidates: Iterable<File?>): List<File> =
        candidates
            .mapNotNull { candidate -> candidate?.let { runCatching { it.canonicalFile }.getOrNull() } }
            .distinct()

    /**
     * Confine native file operations to canonicalized app-owned directories so JS
     * cannot read, resize, or delete arbitrary paths outside the app sandbox.
     * Rejects blank, relative, root-directory, and out-of-sandbox paths.
     */
    fun confine(rawPath: String, allowedRoots: List<File>): File {
        val trimmed = rawPath.trim()
        if (trimmed.isEmpty()) {
            throw IllegalArgumentException("File path must not be blank")
        }
        if (trimmed.contains('\u0000')) {
            throw IllegalArgumentException("File path must not contain NUL bytes")
        }
        val file = File(trimmed)
        if (!file.isAbsolute) {
            throw IllegalArgumentException("File path must be absolute")
        }
        val canonical = file.canonicalFile
        val canonicalPath = canonical.path
        val allowed = allowedRoots.any { root ->
            val rootPath = runCatching { root.canonicalFile.path }.getOrNull() ?: return@any false
            val trimmedRoot = rootPath.trimEnd(File.separatorChar)
            if (trimmedRoot.isEmpty()) return@any false
            val rootPrefix = trimmedRoot + File.separatorChar
            canonicalPath.startsWith(rootPrefix)
        }
        if (!allowed) {
            throw SecurityException("File path is outside allowed app directories")
        }
        return canonical
    }
}
