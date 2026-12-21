package dev.barrelmaker.obscura

import java.io.File

internal object AppFiles {
    const val RESIZED_DIR_NAME = "resized"
    const val ORPHAN_MAX_AGE_MS = 60L * 60L * 1000L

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

    /**
     * Best-effort cleanup of orphaned regular files in [dir] whose last-modified
     * timestamp is strictly older than [cutoffMs]. Leaves subdirectories, hidden
     * files, and newer files untouched so active captures are never deleted across
     * bridge reloads. Returns the number of deleted files.
     */
    fun sweepOrphanedFiles(dir: File, cutoffMs: Long): Int {
        if (!dir.isDirectory) return 0
        val entries = dir.listFiles() ?: return 0
        var deleted = 0
        for (entry in entries) {
            if (entry.name.startsWith(".") || !entry.isFile) continue
            val modified = entry.lastModified()
            if (modified in 1L until cutoffMs && entry.delete()) {
                deleted++
            }
        }
        return deleted
    }
}
