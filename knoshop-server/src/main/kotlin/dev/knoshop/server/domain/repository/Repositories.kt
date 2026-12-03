package dev.knoshop.server.domain.repository

import dev.knoshop.server.domain.entity.AuditLog
import dev.knoshop.server.domain.entity.OsRelease
import dev.knoshop.server.domain.entity.Pack
import dev.knoshop.server.domain.entity.PackItem
import dev.knoshop.server.domain.entity.Script
import dev.knoshop.server.domain.entity.SoftwareVersion
import org.springframework.data.domain.Page
import org.springframework.data.domain.Pageable
import org.springframework.data.jpa.repository.JpaRepository
import java.util.UUID

interface OsReleaseRepository : JpaRepository<OsRelease, UUID> {
    fun findByFamilyAndVersionAndArchAndEnabledTrue(
        family: String,
        version: String,
        arch: String
    ): OsRelease?

    fun findByFamilyAndArchAndEnabledTrue(family: String, arch: String): List<OsRelease>
    fun findByFamilyAndEnabledTrue(family: String): List<OsRelease>
    fun findByFamilyAndVersionAndArch(family: String, version: String, arch: String): OsRelease?
}

interface SoftwareRepository : JpaRepository<dev.knoshop.server.domain.entity.Software, UUID> {
    fun findByKey(key: String): dev.knoshop.server.domain.entity.Software?
}

interface SoftwareVersionRepository : JpaRepository<SoftwareVersion, UUID> {
    fun findAllByOsReleaseIdAndPublishedTrue(osReleaseId: UUID): List<SoftwareVersion>
    fun findByOsReleaseIdAndSoftwareIdAndVersionAndPublishedTrue(
        osReleaseId: UUID,
        softwareId: UUID,
        version: String
    ): SoftwareVersion?

    fun findAllByOsReleaseIdAndSoftwareIdAndPublishedTrue(
        osReleaseId: UUID,
        softwareId: UUID
    ): List<SoftwareVersion>
}

interface PackRepository : JpaRepository<Pack, UUID> {
    fun findByCodeAndEnabledTrue(code: String): Pack?
    fun findAllByEnabledTrue(): List<Pack>
    fun findByCode(code: String): Pack?
}

interface PackItemRepository : JpaRepository<PackItem, UUID> {
    fun findAllByPackIdOrderBySortOrderAsc(packId: UUID): List<PackItem>
}

interface ScriptRepository : JpaRepository<Script, UUID> {
    fun findFirstByPackIdAndPublishedAtNotNullOrderByPublishedAtDesc(packId: UUID): Script?
    fun findAllByPackId(packId: UUID): List<Script>
}

interface AuditLogRepository : JpaRepository<AuditLog, UUID> {
    fun findAllByOrderByTsDesc(pageable: Pageable): Page<AuditLog>
}
