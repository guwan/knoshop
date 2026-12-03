package dev.knoshop.server.domain

import com.github.benmanes.caffeine.cache.Cache
import com.github.benmanes.caffeine.cache.Caffeine
import dev.knoshop.server.api.dto.OsMatchDto
import dev.knoshop.server.api.dto.PackDto
import dev.knoshop.server.api.dto.ResolveRequestDto
import dev.knoshop.server.api.dto.ResolveResponseDto
import dev.knoshop.server.api.dto.ResolvedItemDto
import dev.knoshop.server.api.dto.ResolvedScriptDto
import dev.knoshop.server.domain.entity.OsRelease
import dev.knoshop.server.domain.entity.SoftwareVersion
import dev.knoshop.server.domain.repository.OsReleaseRepository
import dev.knoshop.server.domain.repository.PackItemRepository
import dev.knoshop.server.domain.repository.PackRepository
import dev.knoshop.server.domain.repository.ScriptRepository
import dev.knoshop.server.domain.repository.SoftwareVersionRepository
import dev.knoshop.server.support.ApiException
import dev.knoshop.server.support.ErrorCodes
import io.micrometer.core.instrument.MeterRegistry
import org.springframework.beans.factory.annotation.Value
import org.springframework.http.HttpStatus
import org.springframework.stereotype.Service
import org.springframework.transaction.annotation.Transactional
import java.time.Duration
import java.util.UUID
import java.util.concurrent.atomic.AtomicLong

/**
 * 版本解析核心。匹配顺序严格遵循规范第 12 章：
 * exact → fallback-version → fallback-arch → KSH-4404；未发布的版本一律跳过。
 *
 * 缓存使用 Caffeine 手工管理而非 @Cacheable，这样可以在响应中给出 cached 标记，
 * 并区分命中/未命中计入 Micrometer；失效入口统一为 invalidate()。
 */
@Service
@Transactional(readOnly = true)
class ResolveService(
    private val osReleaseRepository: OsReleaseRepository,
    private val softwareVersionRepository: SoftwareVersionRepository,
    private val packRepository: PackRepository,
    private val packItemRepository: PackItemRepository,
    private val scriptRepository: ScriptRepository,
    meterRegistry: MeterRegistry,
    @Value("\${knoshop.resolve.cache-ttl-minutes:5}") cacheTtlMinutes: Long
) {
    private val cache: Cache<String, ResolveResponseDto> = Caffeine.newBuilder()
        .maximumSize(2000)
        .expireAfterWrite(Duration.ofMinutes(cacheTtlMinutes))
        .build()

    private val hitCount = AtomicLong()
    private val missCount = AtomicLong()
    private val fallbackCount = AtomicLong()

    init {
        meterRegistry.gauge("knshop.resolve.cache.hits", hitCount) { it.get().toDouble() }
        meterRegistry.gauge("knshop.resolve.cache.misses", missCount) { it.get().toDouble() }
        meterRegistry.gauge("knshop.resolve.fallbacks", fallbackCount) { it.get().toDouble() }
        meterRegistry.counter("knshop.resolve.requests")
    }

    companion object {
        /** 轻量版本比较：数字段按数值比，非数字段按字典序，数字小于文本。 */
        fun compareVersions(a: String, b: String): Int {
            val pa = a.split(Regex("[.\\-_]")).map { it.lowercase() }
            val pb = b.split(Regex("[.\\-_]")).map { it.lowercase() }
            for (i in 0 until minOf(pa.size, pb.size)) {
                val na = pa[i].toLongOrNull()
                val nb = pb[i].toLongOrNull()
                val c = when {
                    na != null && nb != null -> na.compareTo(nb)
                    na != null -> -1
                    nb != null -> 1
                    else -> pa[i].compareTo(pb[i])
                }
                if (c != 0) return c
            }
            return pa.size.compareTo(pb.size)
        }
    }

    fun resolve(req: ResolveRequestDto): ResolveResponseDto {
        val key = cacheKey(req)
        cache.getIfPresent(key)?.let { cached ->
            hitCount.incrementAndGet()
            return cached.copy(cached = true)
        }
        missCount.incrementAndGet()

        val (os, matched, fromVersion) = matchOs(req.osFamily, req.osVersion, req.arch)
        if (matched != "exact") fallbackCount.incrementAndGet()

        val pack = packRepository.findByCodeAndEnabledTrue(req.packCode)
            ?: throw ApiException(
                HttpStatus.NOT_FOUND,
                ErrorCodes.NOT_FOUND,
                "pack not found or disabled: ${req.packCode}"
            )

        val publishedVersions = softwareVersionRepository.findAllByOsReleaseIdAndPublishedTrue(os.id!!)
            .groupBy { it.software.id }

        val items = mutableListOf<ResolvedItemDto>()
        for (item in packItemRepository.findAllByPackIdOrderBySortOrderAsc(pack.id!!)) {
            val softwareKey = item.software.key
            val candidates = publishedVersions[item.software.id].orEmpty()
            val chosen = req.overrides?.get(softwareKey)
                ?.let { v -> candidates.firstOrNull { it.version == v } }
                ?: item.defaultVersion
                    ?.let { v -> candidates.firstOrNull { it.version == v } }
                ?: candidates.sortedWith { a, b -> compareVersions(a.version, b.version) }.lastOrNull()

            if (chosen == null) {
                if (item.required) {
                    throw ApiException(
                        HttpStatus.NOT_FOUND,
                        ErrorCodes.UNSUPPORTED_OS,
                        "no published version for required software: $softwareKey",
                        mapOf("osReleaseId" to os.id, "pack" to req.packCode)
                    )
                }
                continue
            }

            val alternatives = (item.alternativesCsv
                ?.split(",")
                ?.map { it.trim() }
                ?.filter { it.isNotEmpty() }
                ?: emptyList()) + candidates.map { it.version }
            items += chosen.toDto(alternatives.distinct().sortedWith(::compareVersions))
        }

        val script = scriptRepository.findFirstByPackIdAndPublishedAtNotNullOrderByPublishedAtDesc(pack.id)
            ?: throw ApiException(
                HttpStatus.NOT_FOUND,
                ErrorCodes.NOT_FOUND,
                "no published script for pack: ${req.packCode}"
            )

        val response = ResolveResponseDto(
            traceId = UUID.randomUUID().toString(),
            os = OsMatchDto(os.family, req.osVersion, req.arch, matched, fromVersion),
            pack = PackDto(pack.code, pack.name, pack.description),
            items = items,
            script = ResolvedScriptDto(script.repo, script.ref, script.path, script.sha256),
            cached = false
        )
        cache.put(key, response)
        return response
    }

    fun invalidate() {
        cache.invalidateAll()
    }

    private fun cacheKey(req: ResolveRequestDto): String = listOf(
        req.osFamily.lowercase(),
        req.osVersion,
        req.arch.lowercase(),
        req.packCode.lowercase(),
        req.overrides?.entries?.sortedBy { it.key }?.joinToString(",") { "${it.key}=${it.value}" } ?: ""
    ).joinToString("|")

    fun matchOsRelease(family: String, version: String, arch: String): Triple<OsRelease, String, String?> =
        matchOs(family, version, arch)

    private fun matchOs(family: String, version: String, arch: String): Triple<OsRelease, String, String?> {
        osReleaseRepository.findByFamilyAndVersionAndArchAndEnabledTrue(family, version, arch)?.let {
            return Triple(it, "exact", null)
        }

        osReleaseRepository.findByFamilyAndArchAndEnabledTrue(family, arch)
            .filter { compareVersions(it.version, version) <= 0 }
            .sortedWith { a, b -> compareVersions(a.version, b.version) }
            .lastOrNull()
            ?.let { return Triple(it, "fallback-version", it.version) }

        osReleaseRepository.findByFamilyAndArchAndEnabledTrue(family, "any")
            .filter { compareVersions(it.version, version) <= 0 }
            .sortedWith { a, b -> compareVersions(a.version, b.version) }
            .lastOrNull()
            ?.let { return Triple(it, "fallback-arch", it.version) }

        val available = osReleaseRepository.findByFamilyAndEnabledTrue(family)
            .map { "${it.version}/${it.arch}" }
        throw ApiException(
            HttpStatus.NOT_FOUND,
            ErrorCodes.UNSUPPORTED_OS,
            "unsupported OS release",
            mapOf("family" to family, "version" to version, "arch" to arch, "available" to available)
        )
    }

    private fun SoftwareVersion.toDto(alternatives: List<String>) = ResolvedItemDto(
        key = software.key,
        version = version,
        method = method,
        source = source,
        packageName = packageName,
        vendor = vendor,
        alternatives = alternatives,
        notes = notes
    )
}
