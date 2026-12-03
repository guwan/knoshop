package dev.knoshop.server.infra.security

import dev.knoshop.server.api.dto.ApiErrorBody
import dev.knoshop.server.support.ErrorCodes
import jakarta.servlet.FilterChain
import jakarta.servlet.http.HttpServletRequest
import jakarta.servlet.http.HttpServletResponse
import org.springframework.beans.factory.annotation.Value
import org.springframework.context.annotation.Bean
import org.springframework.context.annotation.Configuration
import org.springframework.http.HttpStatus
import org.springframework.security.authentication.UsernamePasswordAuthenticationToken
import org.springframework.security.config.annotation.web.builders.HttpSecurity
import org.springframework.security.config.annotation.web.configuration.EnableWebSecurity
import org.springframework.security.config.http.SessionCreationPolicy
import org.springframework.security.core.context.SecurityContextHolder
import org.springframework.security.crypto.bcrypt.BCryptPasswordEncoder
import org.springframework.security.web.SecurityFilterChain
import org.springframework.security.web.authentication.UsernamePasswordAuthenticationFilter
import org.springframework.web.filter.OncePerRequestFilter
import java.nio.charset.StandardCharsets
import java.security.MessageDigest
import java.util.UUID

@Configuration
@EnableWebSecurity
class SecurityConfig {

    @Bean
    fun passwordEncoder() = BCryptPasswordEncoder(12)

    @Bean
    fun apiKeyFilter(@Value("\${knoshop.api-key}") apiKey: String) = ApiKeyFilter(apiKey)

    @Bean
    fun adminJwtFilter(jwtService: JwtService) = AdminJwtFilter(jwtService)

    @Bean
    fun securityFilterChain(
        http: HttpSecurity,
        apiKeyFilter: ApiKeyFilter,
        adminJwtFilter: AdminJwtFilter
    ): SecurityFilterChain {
        http
            .csrf { it.disable() }
            .cors { it.disable() }
            .sessionManagement { it.sessionCreationPolicy(SessionCreationPolicy.STATELESS) }
            .authorizeHttpRequests {
                it.requestMatchers("/actuator/health", "/actuator/info").permitAll()
                it.requestMatchers("/v3/api-docs/**", "/swagger-ui/**", "/swagger-ui.html").permitAll()
                it.requestMatchers("/api/v1/admin/auth/**").permitAll()
                it.requestMatchers("/api/v1/admin/**").authenticated()
                it.requestMatchers("/api/v1/**").authenticated()
                it.anyRequest().denyAll()
            }
            .addFilterBefore(adminJwtFilter, UsernamePasswordAuthenticationFilter::class.java)
            .addFilterBefore(apiKeyFilter, UsernamePasswordAuthenticationFilter::class.java)
            .exceptionHandling {
                it.authenticationEntryPoint { _, response, _ -> writeError(response, HttpStatus.UNAUTHORIZED, ErrorCodes.UNAUTHORIZED, "authentication required") }
                it.accessDeniedHandler { _, response, _ -> writeError(response, HttpStatus.FORBIDDEN, ErrorCodes.FORBIDDEN, "access denied") }
            }
        return http.build()
    }

    private fun writeError(response: HttpServletResponse, status: HttpStatus, code: String, message: String) {
        response.status = status.value()
        response.contentType = "application/json;charset=utf-8"
        val body = ApiErrorBody(code, message, emptyMap(), UUID.randomUUID().toString())
        response.writer.write(
            "{\"code\":\"${body.code}\",\"message\":\"${body.message}\",\"details\":{},\"traceId\":\"${body.traceId}\"}"
        )
    }
}

/** 机器接口：X-Api-Key 常量时间比较。 */
class ApiKeyFilter(
    @Value("\${knoshop.api-key}") private val apiKey: String
) : OncePerRequestFilter() {
    override fun shouldNotFilter(request: HttpServletRequest): Boolean =
        !request.requestURI.startsWith("/api/v1/") ||
            request.requestURI.startsWith("/api/v1/admin/")

    override fun doFilterInternal(
        request: HttpServletRequest,
        response: HttpServletResponse,
        filterChain: FilterChain
    ) {
        val presented = request.getHeader("X-Api-Key") ?: ""
        if (!constantTimeEquals(presented, apiKey)) {
            response.status = 401
            response.contentType = "application/json;charset=utf-8"
            response.writer.write("{\"code\":\"KSH-4010\",\"message\":\"invalid api key\",\"details\":{},\"traceId\":\"${UUID.randomUUID()}\"}")
            return
        }
        SecurityContextHolder.getContext().authentication =
            UsernamePasswordAuthenticationToken("machine", null, emptyList())
        filterChain.doFilter(request, response)
    }
}

/** 管理端接口：Bearer JWT。 */
class AdminJwtFilter(
    private val jwtService: JwtService
) : OncePerRequestFilter() {
    override fun shouldNotFilter(request: HttpServletRequest): Boolean =
        !request.requestURI.startsWith("/api/v1/admin/") ||
            request.requestURI.startsWith("/api/v1/admin/auth/")

    override fun doFilterInternal(
        request: HttpServletRequest,
        response: HttpServletResponse,
        filterChain: FilterChain
    ) {
        val header = request.getHeader("Authorization") ?: ""
        val token = header.removePrefix("Bearer ").takeIf { header.startsWith("Bearer ") }
        val username = token?.let { jwtService.validateAccess(it) }
        if (username == null) {
            response.status = 401
            response.contentType = "application/json;charset=utf-8"
            response.writer.write("{\"code\":\"KSH-4010\",\"message\":\"invalid or expired token\",\"details\":{},\"traceId\":\"${UUID.randomUUID()}\"}")
            return
        }
        request.setAttribute("adminUser", username)
        SecurityContextHolder.getContext().authentication =
            UsernamePasswordAuthenticationToken(username, null, emptyList())
        filterChain.doFilter(request, response)
    }
}

private fun constantTimeEquals(a: String, b: String): Boolean {
    val da = MessageDigest.getInstance("SHA-256").digest(a.toByteArray(StandardCharsets.UTF_8))
    val db = MessageDigest.getInstance("SHA-256").digest(b.toByteArray(StandardCharsets.UTF_8))
    return MessageDigest.isEqual(da, db)
}
