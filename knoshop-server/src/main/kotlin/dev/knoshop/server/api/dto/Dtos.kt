package dev.knoshop.server.api.dto

import dev.knoshop.server.domain.entity.AuditLog
import dev.knoshop.server.domain.entity.OsRelease
import java.time.Instant
import java.time.LocalDate

data class ApiErrorBody(
    val code: String,
    val message: String,
    val details: Map<String, Any?> = emptyMap(),
    val traceId: String
)

data class ResolveRequestDto(
    val osFamily: String,
    val osVersion: String,
    val arch: String,
    val packCode: String,
    val overrides: Map<String, String>? = null
)

data class ResolvedItemDto(
    val key: String,
    val version: String,
    val method: String,
    val source: String,
    val packageName: String? = null,
    val vendor: String? = null,
    val alternatives: List<String> = emptyList(),
    val notes: String? = null
)

data class ResolvedScriptDto(
    val repo: String,
    val ref: String,
    val path: String,
    val sha256: String
)

data class ResolveResponseDto(
    val traceId: String,
    val os: OsMatchDto,
    val pack: PackDto,
    val items: List<ResolvedItemDto>,
    val script: ResolvedScriptDto,
    val cached: Boolean = false
)

data class OsMatchDto(
    val family: String,
    val version: String,
    val arch: String,
    val matched: String,
    val fromVersion: String? = null
)

data class PackDto(
    val code: String,
    val name: String,
    val description: String? = null
)

data class PackageDto(
    val key: String,
    val version: String,
    val method: String,
    val source: String,
    val packageName: String? = null,
    val vendor: String? = null,
    val published: Boolean = true
)

data class ScriptDto(
    val repo: String,
    val ref: String,
    val path: String,
    val sha256: String,
    val publishedAt: Instant?
)

data class AdminLoginRequest(val username: String, val password: String)
data class TokenResponse(val accessToken: String, val refreshToken: String, val expiresIn: Long)
data class RefreshRequest(val refreshToken: String)

data class OsReleaseDto(
    val id: String? = null,
    val family: String,
    val version: String,
    val arch: String,
    val codename: String? = null,
    val eolDate: LocalDate? = null,
    val enabled: Boolean = true
) {
    companion object {
        fun from(entity: OsRelease) = OsReleaseDto(
            id = entity.id?.toString(),
            family = entity.family,
            version = entity.version,
            arch = entity.arch,
            codename = entity.codename,
            eolDate = entity.eolDate,
            enabled = entity.enabled
        )
    }
}

data class SoftwareVersionDto(
    val id: String? = null,
    val softwareKey: String,
    val osReleaseId: String,
    val version: String,
    val method: String,
    val source: String,
    val packageName: String? = null,
    val vendor: String? = null,
    val notes: String? = null,
    val published: Boolean = true
)

data class AuditLogDto(
    val id: String,
    val operator: String,
    val action: String,
    val target: String,
    val beforeJson: String?,
    val afterJson: String?,
    val ts: Instant
) {
    companion object {
        fun from(entity: AuditLog) = AuditLogDto(
            id = entity.id.toString(),
            operator = entity.operator,
            action = entity.action,
            target = entity.target,
            beforeJson = entity.beforeJson,
            afterJson = entity.afterJson,
            ts = entity.ts
        )
    }
}

data class ResolveTestRequest(
    val osFamily: String,
    val osVersion: String,
    val arch: String,
    val packCode: String,
    val overrides: Map<String, String>? = null
)
