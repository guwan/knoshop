package dev.knoshop.server.infra.security

import io.jsonwebtoken.Claims
import io.jsonwebtoken.Jwts
import io.jsonwebtoken.io.Decoders
import io.jsonwebtoken.security.Keys
import org.springframework.beans.factory.annotation.Value
import org.springframework.stereotype.Service
import java.time.Instant
import java.util.Date
import java.util.UUID
import javax.crypto.SecretKey

@Service
class JwtService(
    @Value("\${knoshop.admin.jwt-secret}") secret: String,
    @Value("\${knoshop.admin.access-minutes:30}") private val accessMinutes: Long,
    @Value("\${knoshop.admin.refresh-days:7}") private val refreshDays: Long
) {
    private val key: SecretKey = Keys.hmacShaKeyFor(Decoders.BASE64.decode(secret))

    fun issue(username: String): TokenPair {
        val now = Instant.now()
        val access = Jwts.builder()
            .subject(username)
            .id(UUID.randomUUID().toString())
            .issuedAt(Date.from(now))
            .expiration(Date.from(now.plusSeconds(accessMinutes * 60)))
            .claim("typ", "access")
            .signWith(key)
            .compact()
        val refresh = Jwts.builder()
            .subject(username)
            .id(UUID.randomUUID().toString())
            .issuedAt(Date.from(now))
            .expiration(Date.from(now.plusSeconds(refreshDays * 86400)))
            .claim("typ", "refresh")
            .signWith(key)
            .compact()
        return TokenPair(access, refresh, accessMinutes * 60)
    }

    fun parse(token: String): Claims =
        Jwts.parser().verifyWith(key).build().parseSignedClaims(token).payload

    fun validateAccess(token: String): String? = runCatching {
        val claims = parse(token)
        if (claims["typ"] == "access" && claims.expiration.after(Date())) claims.subject else null
    }.getOrNull()

    fun validateRefresh(token: String): String? = runCatching {
        val claims = parse(token)
        if (claims["typ"] == "refresh" && claims.expiration.after(Date())) claims.subject else null
    }.getOrNull()

    data class TokenPair(val accessToken: String, val refreshToken: String, val expiresIn: Long)
}
