package dev.knoshop.server.domain.entity

import jakarta.persistence.Column
import jakarta.persistence.Entity
import jakarta.persistence.FetchType
import jakarta.persistence.Id
import jakarta.persistence.JoinColumn
import jakarta.persistence.ManyToOne
import jakarta.persistence.Table
import jakarta.persistence.UniqueConstraint
import java.time.Instant
import java.time.LocalDate
import java.util.UUID

@Entity
@Table(name = "os_release", uniqueConstraints = [UniqueConstraint(columnNames = ["family", "version", "arch"])])
class OsRelease(
    @Id
    var id: UUID? = null,

    @Column(nullable = false)
    var family: String = "",

    @Column(nullable = false)
    var version: String = "",

    var codename: String? = null,

    @Column(nullable = false)
    var arch: String = "",

    var eolDate: LocalDate? = null,

    @Column(nullable = false)
    var enabled: Boolean = true,

    @Column(nullable = false)
    var createdAt: Instant = Instant.now(),

    @Column(nullable = false)
    var updatedAt: Instant = Instant.now()
)

@Entity
@Table(name = "software", uniqueConstraints = [UniqueConstraint(columnNames = ["key"])])
class Software(
    @Id
    var id: UUID? = null,

    @Column(name = "key", nullable = false)
    var key: String = "",

    @Column(name = "display_name", nullable = false)
    var displayName: String = "",

    var category: String? = null,

    @Column(nullable = false)
    var createdAt: Instant = Instant.now()
)

@Entity
@Table(name = "software_version")
class SoftwareVersion(
    @Id
    var id: UUID? = null,

    @ManyToOne(fetch = FetchType.LAZY)
    @JoinColumn(name = "software_id", nullable = false)
    var software: Software = Software(),

    @ManyToOne(fetch = FetchType.LAZY)
    @JoinColumn(name = "os_release_id", nullable = false)
    var osRelease: OsRelease = OsRelease(),

    @Column(nullable = false)
    var version: String = "",

    @Column(nullable = false)
    var method: String = "tarball",

    @Column(nullable = false)
    var source: String = "",

    @Column(name = "package_name")
    var packageName: String? = null,

    var vendor: String? = null,

    var notes: String? = null,

    @Column(nullable = false)
    var published: Boolean = false,

    @Column(nullable = false)
    var createdAt: Instant = Instant.now(),

    @Column(nullable = false)
    var updatedAt: Instant = Instant.now()
)

@Entity
@Table(name = "pack", uniqueConstraints = [UniqueConstraint(columnNames = ["code"])])
class Pack(
    @Id
    var id: UUID? = null,

    @Column(nullable = false)
    var code: String = "",

    @Column(nullable = false)
    var name: String = "",

    var description: String? = null,

    @Column(nullable = false)
    var enabled: Boolean = true,

    @Column(nullable = false)
    var createdAt: Instant = Instant.now()
)

@Entity
@Table(name = "pack_item")
class PackItem(
    @Id
    var id: UUID? = null,

    @ManyToOne(fetch = FetchType.LAZY)
    @JoinColumn(name = "pack_id", nullable = false)
    var pack: Pack = Pack(),

    @ManyToOne(fetch = FetchType.LAZY)
    @JoinColumn(name = "software_id", nullable = false)
    var software: Software = Software(),

    @Column(nullable = false)
    var required: Boolean = true,

    @Column(name = "default_version")
    var defaultVersion: String? = null,

    @Column(name = "alternatives_csv")
    var alternativesCsv: String? = null,

    @Column(name = "sort_order", nullable = false)
    var sortOrder: Int = 0
)

@Entity
@Table(name = "script")
class Script(
    @Id
    var id: UUID? = null,

    @ManyToOne(fetch = FetchType.LAZY)
    @JoinColumn(name = "pack_id", nullable = false)
    var pack: Pack = Pack(),

    @Column(nullable = false)
    var repo: String = "",

    @Column(nullable = false)
    var ref: String = "",

    @Column(nullable = false)
    var path: String = "",

    @Column(name = "sha256", nullable = false)
    var sha256: String = "",

    var publishedAt: Instant? = null,

    @Column(nullable = false)
    var createdAt: Instant = Instant.now()
)

@Entity
@Table(name = "audit_log")
class AuditLog(
    @Id
    var id: UUID? = null,

    @Column(nullable = false)
    var operator: String = "",

    @Column(nullable = false)
    var action: String = "",

    @Column(nullable = false)
    var target: String = "",

    @Column(name = "before_json", columnDefinition = "text")
    var beforeJson: String? = null,

    @Column(name = "after_json", columnDefinition = "text")
    var afterJson: String? = null,

    @Column(nullable = false)
    var ts: Instant = Instant.now()
)
