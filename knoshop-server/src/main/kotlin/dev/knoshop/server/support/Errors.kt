package dev.knoshop.server.support

import dev.knoshop.server.api.dto.ApiErrorBody
import org.springframework.http.HttpStatus
import org.springframework.http.ResponseEntity
import org.springframework.web.bind.MethodArgumentNotValidException
import org.springframework.web.bind.annotation.ExceptionHandler
import org.springframework.web.bind.annotation.RestControllerAdvice
import java.util.UUID

object ErrorCodes {
    const val UNAUTHORIZED = "KSH-4010"
    const val FORBIDDEN = "KSH-4030"
    const val NOT_FOUND = "KSH-4040"
    const val VALIDATION = "KSH-4220"
    const val UNSUPPORTED_OS = "KSH-4404"
    const val CATALOG_UNAVAILABLE = "KSH-5301"
}

class ApiException(
    val status: HttpStatus,
    val errorCode: String,
    message: String,
    val details: Map<String, Any?> = emptyMap()
) : RuntimeException(message)

@RestControllerAdvice
class GlobalExceptionHandler {

    @ExceptionHandler(ApiException::class)
    fun handleApi(ex: ApiException): ResponseEntity<ApiErrorBody> =
        ResponseEntity.status(ex.status).body(
            ApiErrorBody(ex.errorCode, ex.message ?: "request failed", ex.details, UUID.randomUUID().toString())
        )

    @ExceptionHandler(MethodArgumentNotValidException::class)
    fun handleValidation(ex: MethodArgumentNotValidException): ResponseEntity<ApiErrorBody> {
        val fields = ex.bindingResult.fieldErrors.associate { it.field to it.defaultMessage }
        return ResponseEntity.badRequest().body(
            ApiErrorBody(ErrorCodes.VALIDATION, "invalid request", fields, UUID.randomUUID().toString())
        )
    }

    @ExceptionHandler(Exception::class)
    fun handleGeneric(ex: Exception): ResponseEntity<ApiErrorBody> =
        ResponseEntity.status(HttpStatus.INTERNAL_SERVER_ERROR).body(
            ApiErrorBody("KSH-5000", ex.message ?: "internal error", emptyMap(), UUID.randomUUID().toString())
        )
}
