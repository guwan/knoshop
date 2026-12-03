package dev.knoshop.server.api

import dev.knoshop.server.api.dto.AdminLoginRequest
import dev.knoshop.server.api.dto.AuditLogDto
import dev.knoshop.server.api.dto.OsReleaseDto
import dev.knoshop.server.api.dto.RefreshRequest
import dev.knoshop.server.api.dto.ResolveRequestDto
import dev.knoshop.server.api.dto.ResolveTestRequest
import dev.knoshop.server.api.dto.SoftwareVersionDto
import dev.knoshop.server.api.dto.TokenResponse
import dev.knoshop.server.domain.ResolveService
import dev.knoshop.server.domain.entity.OsRelease
import dev.knoshop.server.domain.entity.Pack
import dev.knoshop.server.domain.entity.Script
import dev.knoshop.server.domain.entity.Software
import dev.knoshop.server.domain.entity.SoftwareVersion
import dev.knoshop.server.domain.repository.AuditLogRepository
import dev.knoshop.server.domain.repository.OsReleaseRepository
import dev.knoshop.server.domain.repository.PackRepository
import dev.knoshop.server.domain.repository.ScriptRepository
import dev.knoshop.server.domain.repository.SoftwareRepository
import dev.knoshop.server.domain.repository.SoftwareVersionRepository
import dev.knoshop.server.infra.AuditService
import dev.knoshop.server.infra.security.JwtService
import dev.knoshop.server.support.ApiException
import dev.knoshop.server.support.ErrorCodes
import org.springframework.beans.factory.annotation.Value
import org.springframework.data.domain.PageRequest
import org.springframework.http.HttpStatus
import org.springframework.security.crypto.password.PasswordEncoder
import org.springframework.transaction.annotation.Transactional
import org.springframework.web.bind.annotation.DeleteMapping
import org.springframework.web.bind.annotation.GetMapping
import org.springframework.web.bind.annotation.PathVariable
import org.springframework.web.bind.annotation.PostMapping
import org.springframework.web.bind.annotation.PutMapping
import org.springframework.web.bind.annotation.RequestBody
import org.springframework.web.bind.annotation.RequestHeader
import org.springframework.web.bind.annotation.RequestMapping
import org.springframework.web.bind.annotation.RequestParam
import org.springframework.web.bind.annotation.RestController
import java.time.Instant
import java.time.LocalDate
import java.util.UUID

@RestController
@RequestMapping("/api/v1/admin")
class AdminController(
    private val osReleaseRepository: OsReleaseRepository,
    private val softwareRepository: SoftwareRepository,
    private val softwareVersionRepository: SoftwareVersionRepository,
    private val packRepository: PackRepository,
    private val scriptRepository: ScriptRepository,
    private val auditLogRepository: AuditLogRepository,
    private val resolveService: ResolveService,
    private val auditService: AuditService,
    private val jwtService: JwtService,
    private val passwordEncoder: PasswordEncoder,
    @Value("\${knoshop.admin.bootstrap-username:admin}") private val bootstrapUser: String,
    @Value("\${knoshop.admin.bootstrap-password}") private val bootstrapPassword: String
) {
    /** 明文仅用于首次启动注入；进入内存后立即用 BCrypt(cost=12) 散列，不落库、不回显。 */
    private val bootstrapHash: String =
        if (bootstrapPassword.startsWith("\$2")) bootstrapPassword else passwordEncoder.encode(bootstrapPassword)

    @PostMapping("/auth/login")
    fun login(@RequestBody body: AdminLoginRequest): TokenResponse {
        val userMatches = body.username == bootstrapUser
        val passwordMatches = passwordEncoder.matches(body.password, bootstrapHash)
        if (!userMatches || !passwordMatches) {
            throw ApiException(HttpStatus.UNAUTHORIZED, ErrorCodes.UNAUTHORIZED, "invalid credentials")
        }
        val pair = jwtService.issue(body.username)
        auditService.record(body.username, "login", "admin", after = mapOf("username" to body.username))
        return TokenResponse(pair.accessToken, pair.refreshToken, pair.expiresIn)
    }

    @PostMapping("/auth/refresh")
    fun refresh(@RequestBody body: RefreshRequest): TokenResponse {
        val username = jwtService.validateRefresh(body.refreshToken)
            ?: throw ApiException(HttpStatus.UNAUTHORIZED, ErrorCodes.UNAUTHORIZED, "invalid refresh token")
        val pair = jwtService.issue(username)
        return TokenResponse(pair.accessToken, pair.refreshToken, pair.expiresIn)
    }

    @GetMapping("/os-releases")
    fun osReleases(): List<OsReleaseDto> =
        osReleaseRepository.findAll().map { OsReleaseDto.from(it) }

    @PostMapping("/os-releases")
    @Transactional
    fun createOsRelease(
        @RequestHeader(value = "X-Operator", defaultValue = "admin") operator: String,
        @RequestBody body: OsReleaseDto
    ): OsReleaseDto {
        val entity = osReleaseRepository.save(
            OsRelease(
                id = UUID.randomUUID(),
                family = body.family,
                version = body.version,
                arch = body.arch,
                codename = body.codename,
                eolDate = body.eolDate,
                enabled = body.enabled,
                createdAt = Instant.now(),
                updatedAt = Instant.now()
            )
        )
        afterWrite(operator, "create-os-release", "os_release/${entity.id}", body)
        return OsReleaseDto.from(entity)
    }

    @PutMapping("/os-releases/{id}")
    @Transactional
    fun updateOsRelease(
        @PathVariable id: UUID,
        @RequestHeader(value = "X-Operator", defaultValue = "admin") operator: String,
        @RequestBody body: OsReleaseDto
    ): OsReleaseDto {
        val entity = osReleaseRepository.findById(id)
            .orElseThrow { ApiException(HttpStatus.NOT_FOUND, ErrorCodes.NOT_FOUND, "os release not found") }
        val before = OsReleaseDto.from(entity)
        entity.family = body.family
        entity.version = body.version
        entity.arch = body.arch
        entity.codename = body.codename
        entity.eolDate = body.eolDate
        entity.enabled = body.enabled
        entity.updatedAt = Instant.now()
        afterWrite(operator, "update-os-release", "os_release/$id", before, body)
        return OsReleaseDto.from(entity)
    }

    @DeleteMapping("/os-releases/{id}")
    @Transactional
    fun deleteOsRelease(
        @PathVariable id: UUID,
        @RequestHeader(value = "X-Operator", defaultValue = "admin") operator: String
    ) {
        osReleaseRepository.deleteById(id)
        afterWrite(operator, "delete-os-release", "os_release/$id")
    }

    @GetMapping("/software-versions")
    fun softwareVersions(@RequestParam(required = false) osReleaseId: UUID?): List<SoftwareVersionDto> =
        softwareVersionRepository.findAll()
            .filter { osReleaseId == null || it.osRelease.id == osReleaseId }
            .map { it.toDto() }

    @PostMapping("/software-versions")
    @Transactional
    fun createSoftwareVersion(
        @RequestHeader(value = "X-Operator", defaultValue = "admin") operator: String,
        @RequestBody body: SoftwareVersionDto
    ): SoftwareVersionDto {
        val software = softwareRepository.findByKey(body.softwareKey)
            ?: softwareRepository.save(Software(id = UUID.randomUUID(), key = body.softwareKey, displayName = body.softwareKey))
        val osRelease = osReleaseRepository.findById(UUID.fromString(body.osReleaseId))
            .orElseThrow { ApiException(HttpStatus.NOT_FOUND, ErrorCodes.NOT_FOUND, "os release not found") }
        val entity = softwareVersionRepository.save(
            SoftwareVersion(
                id = UUID.randomUUID(),
                software = software,
                osRelease = osRelease,
                version = body.version,
                method = body.method,
                source = body.source,
                packageName = body.packageName,
                vendor = body.vendor,
                notes = body.notes,
                published = body.published,
                createdAt = Instant.now(),
                updatedAt = Instant.now()
            )
        )
        afterWrite(operator, "create-software-version", "software_version/${entity.id}", body)
        return entity.toDto()
    }

    @PutMapping("/software-versions/{id}")
    @Transactional
    fun updateSoftwareVersion(
        @PathVariable id: UUID,
        @RequestHeader(value = "X-Operator", defaultValue = "admin") operator: String,
        @RequestBody body: SoftwareVersionDto
    ): SoftwareVersionDto {
        val entity = softwareVersionRepository.findById(id)
            .orElseThrow { ApiException(HttpStatus.NOT_FOUND, ErrorCodes.NOT_FOUND, "software version not found") }
        val before = entity.toDto()
        entity.version = body.version
        entity.method = body.method
        entity.source = body.source
        entity.packageName = body.packageName
        entity.vendor = body.vendor
        entity.notes = body.notes
        entity.published = body.published
        entity.updatedAt = Instant.now()
        afterWrite(operator, "update-software-version", "software_version/$id", before, body)
        return entity.toDto()
    }

    @DeleteMapping("/software-versions/{id}")
    @Transactional
    fun deleteSoftwareVersion(
        @PathVariable id: UUID,
        @RequestHeader(value = "X-Operator", defaultValue = "admin") operator: String
    ) {
        softwareVersionRepository.deleteById(id)
        afterWrite(operator, "delete-software-version", "software_version/$id")
    }

    @GetMapping("/packs")
    fun packs() = packRepository.findAll().map {
        mapOf(
            "id" to it.id.toString(),
            "code" to it.code,
            "name" to it.name,
            "description" to it.description,
            "enabled" to it.enabled
        )
    }

    @PostMapping("/packs")
    @Transactional
    fun createPack(
        @RequestHeader(value = "X-Operator", defaultValue = "admin") operator: String,
        @RequestBody body: Map<String, Any>
    ): Map<String, Any?> {
        val entity = packRepository.save(
            Pack(
                id = UUID.randomUUID(),
                code = body["code"]?.toString().orEmpty(),
                name = body["name"]?.toString().orEmpty(),
                description = body["description"]?.toString(),
                enabled = body["enabled"] as? Boolean ?: true
            )
        )
        afterWrite(operator, "create-pack", "pack/${entity.id}", body)
        return mapOf("id" to entity.id.toString(), "code" to entity.code, "name" to entity.name)
    }

    @PutMapping("/packs/{id}/enabled")
    @Transactional
    fun togglePack(
        @PathVariable id: UUID,
        @RequestParam enabled: Boolean,
        @RequestHeader(value = "X-Operator", defaultValue = "admin") operator: String
    ): Map<String, Any?> {
        val entity = packRepository.findById(id)
            .orElseThrow { ApiException(HttpStatus.NOT_FOUND, ErrorCodes.NOT_FOUND, "pack not found") }
        entity.enabled = enabled
        afterWrite(operator, "toggle-pack", "pack/$id", after = mapOf("enabled" to enabled))
        return mapOf("id" to id.toString(), "enabled" to enabled)
    }

    @GetMapping("/scripts")
    fun scripts(@RequestParam packCode: String): List<Map<String, Any?>> {
        val pack = packRepository.findByCode(packCode)
            ?: throw ApiException(HttpStatus.NOT_FOUND, ErrorCodes.NOT_FOUND, "pack not found")
        return scriptRepository.findAllByPackId(pack.id!!).map {
            mapOf(
                "id" to it.id.toString(),
                "repo" to it.repo,
                "ref" to it.ref,
                "path" to it.path,
                "sha256" to it.sha256,
                "publishedAt" to it.publishedAt
            )
        }
    }

    @PostMapping("/scripts")
    @Transactional
    fun createScript(
        @RequestHeader(value = "X-Operator", defaultValue = "admin") operator: String,
        @RequestBody body: Map<String, Any>
    ): Map<String, Any?> {
        val pack = packRepository.findByCode(body["packCode"]?.toString().orEmpty())
            ?: throw ApiException(HttpStatus.NOT_FOUND, ErrorCodes.NOT_FOUND, "pack not found")
        val ref = body["ref"]?.toString().orEmpty()
        if (!Regex("^[0-9a-f]{40}$").matches(ref) && !Regex("^v?\\d+\\.\\d+\\.\\d+.*$").matches(ref)) {
            throw ApiException(HttpStatus.BAD_REQUEST, ErrorCodes.VALIDATION, "script ref must be a tag or commit sha")
        }
        val entity = scriptRepository.save(
            Script(
                id = UUID.randomUUID(),
                pack = pack,
                repo = body["repo"]?.toString().orEmpty(),
                ref = ref,
                path = body["path"]?.toString().orEmpty(),
                sha256 = body["sha256"]?.toString().orEmpty(),
                publishedAt = if (body["published"] as? Boolean == true) Instant.now() else null
            )
        )
        afterWrite(operator, "create-script", "script/${entity.id}", body)
        return mapOf("id" to entity.id.toString(), "ref" to entity.ref, "sha256" to entity.sha256)
    }

    @PostMapping("/resolve/test")
    fun resolveTest(@RequestBody body: ResolveTestRequest) =
        resolveService.resolve(
            ResolveRequestDto(body.osFamily, body.osVersion, body.arch, body.packCode, body.overrides)
        )

    @GetMapping("/audit-logs")
    fun auditLogs(@RequestParam(defaultValue = "0") page: Int, @RequestParam(defaultValue = "50") size: Int) =
        auditLogRepository.findAllByOrderByTsDesc(PageRequest.of(page, size)).map { AuditLogDto.from(it) }

    private fun afterWrite(
        operator: String,
        action: String,
        target: String,
        before: Any? = null,
        after: Any? = null
    ) {
        auditService.record(operator, action, target, before, after)
        resolveService.invalidate()
    }

    private fun SoftwareVersion.toDto() = SoftwareVersionDto(
        id = id.toString(),
        softwareKey = software.key,
        osReleaseId = osRelease.id!!.toString(),
        version = version,
        method = method,
        source = source,
        packageName = packageName,
        vendor = vendor,
        notes = notes,
        published = published
    )
}
