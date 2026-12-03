package dev.knoshop.server.domain

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test

class ResolveServiceTest {

    @Test
    fun `version comparison handles numeric segments`() {
        assertTrue(ResolveService.compareVersions("24.11.0", "22.21.0") > 0)
        assertTrue(ResolveService.compareVersions("1.9.0", "1.10.0") < 0)
        assertTrue(ResolveService.compareVersions("2.47.1", "2.47.1") == 0)
        assertTrue(ResolveService.compareVersions("26.04", "24.04") > 0)
    }

    @Test
    fun `version comparison treats numeric segments below text segments`() {
        assertTrue(ResolveService.compareVersions("1.0.0", "1.0.0-rc1") < 0)
    }

    @Test
    fun `version comparison is consistent with itself`() {
        val versions = listOf("22.21.0", "24.11.0", "1.28.0", "2.47.1")
        val sorted = versions.sortedWith { a, b -> ResolveService.compareVersions(a, b) }
        assertEquals(listOf("1.28.0", "2.47.1", "22.21.0", "24.11.0"), sorted)
    }
}
