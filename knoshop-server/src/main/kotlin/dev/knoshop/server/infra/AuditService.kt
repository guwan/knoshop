package dev.knoshop.server.infra

import com.fasterxml.jackson.databind.ObjectMapper
import dev.knoshop.server.api.dto.ResolveRequestDto
import dev.knoshop.server.domain.entity.AuditLog
import dev.knoshop.server.domain.repository.AuditLogRepository
import org.springframework.stereotype.Service
import org.springframework.transaction.annotation.Transactional
import java.util.UUID

@Service
class AuditService(
    private val repository: AuditLogRepository,
    private val objectMapper: ObjectMapper
) {
    @Transactional
    fun record(
        operator: String,
        action: String,
        target: String,
        before: Any? = null,
        after: Any? = null
    ) {
        repository.save(
            AuditLog(
                id = UUID.randomUUID(),
                operator = operator,
                action = action,
                target = target,
                beforeJson = before?.let { objectMapper.writeValueAsString(it) },
                afterJson = after?.let { objectMapper.writeValueAsString(it) }
            )
        )
    }

    fun recordResolve(operator: String, req: ResolveRequestDto, ok: Boolean, detail: String) {
        record(
            operator = operator,
            action = if (ok) "resolve" else "resolve-failed",
            target = "${req.osFamily}/${req.osVersion}/${req.arch}/${req.packCode}",
            after = mapOf(
                "ok" to ok,
                "detail" to detail,
                "overrides" to (req.overrides ?: emptyMap<String, String>())
            )
        )
    }
}
