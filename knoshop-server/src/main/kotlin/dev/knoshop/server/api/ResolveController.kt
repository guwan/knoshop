package dev.knoshop.server.api

import com.fasterxml.jackson.databind.ObjectMapper
import dev.knoshop.server.api.dto.PackageDto
import dev.knoshop.server.api.dto.PackDto
import dev.knoshop.server.api.dto.ResolveRequestDto
import dev.knoshop.server.api.dto.ResolveResponseDto
import dev.knoshop.server.api.dto.ScriptDto
import dev.knoshop.server.domain.ResolveService
import dev.knoshop.server.domain.repository.PackRepository
import dev.knoshop.server.domain.repository.ScriptRepository
import dev.knoshop.server.domain.repository.SoftwareVersionRepository
import dev.knoshop.server.infra.AuditService
import dev.knoshop.server.support.ApiException
import dev.knoshop.server.support.ErrorCodes
import io.micrometer.core.instrument.MeterRegistry
import org.springframework.http.HttpStatus
import org.springframework.web.bind.annotation.GetMapping
import org.springframework.web.bind.annotation.PathVariable
import org.springframework.web.bind.annotation.RequestMapping
import org.springframework.web.bind.annotation.RequestParam
import org.springframework.web.bind.annotation.RestController

@RestController
@RequestMapping("/api/v1")
class ResolveController(
    private val resolveService: ResolveService,
    private val auditService: AuditService,
    private val packRepository: PackRepository,
    private val scriptRepository: ScriptRepository,
    private val softwareVersionRepository: SoftwareVersionRepository,
    private val objectMapper: ObjectMapper,
    meterRegistry: MeterRegistry
) {
    private val requests = meterRegistry.counter("knshop.resolve.requests")

    @GetMapping("/resolve")
    fun resolve(
        @RequestParam osFamily: String,
        @RequestParam osVersion: String,
        @RequestParam arch: String,
        @RequestParam packCode: String,
        @RequestParam(required = false) overrides: String?
    ): ResolveResponseDto {
        requests.increment()
        val parsedOverrides = overrides
            ?.takeIf { it.isNotBlank() }
            ?.let { runCatching { objectMapper.readValue(it, Map::class.java) }.getOrNull() }
            ?.map { it.key.toString() to it.value.toString() }
            ?.toMap()
        val req = ResolveRequestDto(osFamily, osVersion, arch, packCode, parsedOverrides)
        return runCatching { resolveService.resolve(req) }
            .onFailure { auditService.recordResolve("machine", req, false, it.message ?: "resolve failed") }
            .onSuccess { auditService.recordResolve("machine", req, true, it.os.matched) }
            .getOrThrow()
    }

    @GetMapping("/packs")
    fun packs(): List<PackDto> =
        packRepository.findAllByEnabledTrue().map { PackDto(it.code, it.name, it.description) }

    @GetMapping("/packages")
    fun packages(
        @RequestParam osFamily: String,
        @RequestParam osVersion: String,
        @RequestParam arch: String
    ): List<PackageDto> {
        val (os, _, _) = resolveService.matchOsRelease(osFamily, osVersion, arch)
        return softwareVersionRepository.findAllByOsReleaseIdAndPublishedTrue(os.id!!)
            .map {
                PackageDto(
                    key = it.software.key,
                    version = it.version,
                    method = it.method,
                    source = it.source,
                    packageName = it.packageName,
                    vendor = it.vendor
                )
            }
    }

    @GetMapping("/scripts/{packCode}")
    fun script(@PathVariable packCode: String): ScriptDto {
        val pack = packRepository.findByCodeAndEnabledTrue(packCode)
            ?: throw ApiException(HttpStatus.NOT_FOUND, ErrorCodes.NOT_FOUND, "pack not found: $packCode")
        val script = scriptRepository.findFirstByPackIdAndPublishedAtNotNullOrderByPublishedAtDesc(pack.id!!)
            ?: throw ApiException(HttpStatus.NOT_FOUND, ErrorCodes.NOT_FOUND, "no published script")
        return ScriptDto(script.repo, script.ref, script.path, script.sha256, script.publishedAt)
    }
}
