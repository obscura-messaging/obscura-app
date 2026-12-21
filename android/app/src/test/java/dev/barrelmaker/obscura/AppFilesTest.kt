package dev.barrelmaker.obscura

import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class AppFilesTest {
    @get:Rule
    val tempFolder = TemporaryFolder()

    @Test
    fun confineAllowsDescendantAndRejectsEscapes() {
        val allowedRoot = tempFolder.newFolder("allowed")
        val siblingRoot = tempFolder.newFolder("allowed-sibling")
        val roots = AppFiles.canonicalRoots(listOf(allowedRoot))

        val inside = File(allowedRoot, "nested/photo.jpg")
        assertEquals(inside.canonicalFile, AppFiles.confine(inside.absolutePath, roots))

        val rejectedSecurity = listOf(
            allowedRoot.absolutePath,
            File(allowedRoot, "../allowed-sibling/secret.jpg").absolutePath,
            File(siblingRoot, "secret.jpg").absolutePath,
        )
        for (path in rejectedSecurity) {
            try {
                AppFiles.confine(path, roots)
                throw AssertionError("Expected SecurityException for $path")
            } catch (_: SecurityException) {
                // expected
            }
        }

        val rejectedArgs = listOf("", "   ", "relative/path.jpg", "${inside.absolutePath}\u0000.jpg")
        for (path in rejectedArgs) {
            try {
                AppFiles.confine(path, roots)
                throw AssertionError("Expected IllegalArgumentException for $path")
            } catch (_: IllegalArgumentException) {
                // expected
            }
        }
    }

    @Test
    fun confineRejectsFilesystemRootAsAllowedRoot() {
        val target = tempFolder.newFile("file.jpg")
        try {
            AppFiles.confine(target.absolutePath, listOf(File(File.separator)))
            throw AssertionError("Expected SecurityException when root is /")
        } catch (_: SecurityException) {
            // expected
        }
    }

    @Test
    fun sweepOrphanedFilesRemovesOnlyStaleRegularFiles() {
        val resizedDir = tempFolder.newFolder("resized")
        val cutoffMs = 1_700_000_000_000L

        val stale = File(resizedDir, "stale.jpg").apply {
            writeText("old")
            assertTrue(setLastModified(cutoffMs - 60_000L))
        }
        val boundary = File(resizedDir, "boundary.jpg").apply {
            writeText("at-cutoff")
            assertTrue(setLastModified(cutoffMs))
        }
        val fresh = File(resizedDir, "fresh.jpg").apply {
            writeText("new")
            assertTrue(setLastModified(cutoffMs + 60_000L))
        }
        val hiddenStale = File(resizedDir, ".hidden").apply {
            writeText("hidden")
            assertTrue(setLastModified(cutoffMs - 60_000L))
        }
        val nestedDir = File(resizedDir, "subdir").apply {
            assertTrue(mkdir())
            setLastModified(cutoffMs - 60_000L)
        }

        val deleted = AppFiles.sweepOrphanedFiles(resizedDir, cutoffMs)

        assertEquals(1, deleted)
        assertFalse(stale.exists())
        assertTrue(boundary.exists())
        assertTrue(fresh.exists())
        assertTrue(hiddenStale.exists())
        assertTrue(nestedDir.exists())
        assertEquals(0, AppFiles.sweepOrphanedFiles(File(tempFolder.root, "missing"), cutoffMs))
    }
}
