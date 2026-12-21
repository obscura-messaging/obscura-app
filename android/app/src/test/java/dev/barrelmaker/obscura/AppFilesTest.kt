package dev.barrelmaker.obscura

import java.io.File
import org.junit.Assert.assertEquals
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
}
