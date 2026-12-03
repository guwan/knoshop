import Database from 'better-sqlite3';
import { drizzle, type BetterSQLite3Database } from 'drizzle-orm/better-sqlite3';
import { sqliteTable, text, integer, uniqueIndex, index } from 'drizzle-orm/sqlite-core';
import { and, desc, eq, gt } from 'drizzle-orm';
import { mkdirSync } from 'node:fs';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';
import type { JobInfo, JobStatus, JobStep, LogEvent, ServerInfo, StepStatus } from '@knoshop/contracts';

export const user = sqliteTable('user', {
  id: text('id').primaryKey(),
  username: text('username').notNull().unique(),
  passwordHash: text('password_hash').notNull(),
  role: text('role').notNull().default('admin'),
  createdAt: text('created_at').notNull()
});

export const session = sqliteTable('session', {
  id: text('id').primaryKey(),
  userId: text('user_id').notNull().references(() => user.id),
  tokenHash: text('token_hash').notNull().unique(),
  expiresAt: text('expires_at').notNull(),
  ip: text('ip'),
  ua: text('ua')
});

export const server = sqliteTable('server', {
  id: text('id').primaryKey(),
  name: text('name').notNull(),
  kind: text('kind').notNull(),
  host: text('host').notNull().default(''),
  port: integer('port').notNull().default(22),
  username: text('username').notNull().default(''),
  authType: text('auth_type').notNull().default('none'),
  secretEnc: text('secret_enc'),
  sudoMode: text('sudo_mode').notNull().default('nopasswd'),
  hostKeyFp: text('host_key_fp'),
  status: text('status').notNull().default('unknown'),
  lastCheckedAt: text('last_checked_at'),
  tags: text('tags').notNull().default('[]'),
  createdAt: text('created_at').notNull()
});

export const job = sqliteTable('job', {
  id: text('id').primaryKey(),
  serverId: text('server_id').notNull().references(() => server.id),
  packCode: text('pack_code').notNull(),
  status: text('status').notNull().default('queued'),
  paramsJson: text('params_json').notNull().default('{}'),
  exitCode: integer('exit_code'),
  error: text('error'),
  createdBy: text('created_by').notNull(),
  createdAt: text('created_at').notNull(),
  startedAt: text('started_at'),
  finishedAt: text('finished_at')
});

export const jobStep = sqliteTable('job_step', {
  id: text('id').primaryKey(),
  jobId: text('job_id').notNull().references(() => job.id),
  seq: integer('seq').notNull(),
  key: text('key').notNull(),
  label: text('label').notNull(),
  status: text('status').notNull().default('pending'),
  startedAt: text('started_at'),
  finishedAt: text('finished_at')
}, (table) => [uniqueIndex('uk_job_step').on(table.jobId, table.seq)]);

export const jobLog = sqliteTable('job_log', {
  id: integer('id').primaryKey({ autoIncrement: true }),
  jobId: text('job_id').notNull().references(() => job.id),
  seq: integer('seq').notNull(),
  stream: text('stream').notNull(),
  line: text('line').notNull(),
  level: text('level'),
  ts: text('ts').notNull()
}, (table) => [uniqueIndex('uk_job_log_seq').on(table.jobId, table.seq), index('idx_job_log_job').on(table.jobId)]);

export const setting = sqliteTable('setting', {
  key: text('key').primaryKey(),
  value: text('value').notNull()
});

export const auditLog = sqliteTable('audit_log', {
  id: text('id').primaryKey(),
  actor: text('actor').notNull(),
  action: text('action').notNull(),
  target: text('target').notNull(),
  detailJson: text('detail_json'),
  ts: text('ts').notNull()
});

export const resolveCache = sqliteTable('resolve_cache', {
  key: text('key').primaryKey(),
  payload: text('payload').notNull(),
  fetchedAt: text('fetched_at').notNull()
});

export type Db = BetterSQLite3Database<typeof schema>;
const schema = { user, session, server, job, jobStep, jobLog, setting, auditLog, resolveCache };

const DDL = `
CREATE TABLE IF NOT EXISTS user (
  id TEXT PRIMARY KEY, username TEXT NOT NULL UNIQUE, password_hash TEXT NOT NULL,
  role TEXT NOT NULL DEFAULT 'admin', created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS session (
  id TEXT PRIMARY KEY, user_id TEXT NOT NULL REFERENCES user(id), token_hash TEXT NOT NULL UNIQUE,
  expires_at TEXT NOT NULL, ip TEXT, ua TEXT
);
CREATE TABLE IF NOT EXISTS server (
  id TEXT PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL, host TEXT NOT NULL DEFAULT '',
  port INTEGER NOT NULL DEFAULT 22, username TEXT NOT NULL DEFAULT '', auth_type TEXT NOT NULL DEFAULT 'none',
  secret_enc TEXT, sudo_mode TEXT NOT NULL DEFAULT 'nopasswd', host_key_fp TEXT,
  status TEXT NOT NULL DEFAULT 'unknown', last_checked_at TEXT, tags TEXT NOT NULL DEFAULT '[]',
  created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS job (
  id TEXT PRIMARY KEY, server_id TEXT NOT NULL REFERENCES server(id), pack_code TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'queued', params_json TEXT NOT NULL DEFAULT '{}', exit_code INTEGER,
  error TEXT, created_by TEXT NOT NULL, created_at TEXT NOT NULL, started_at TEXT, finished_at TEXT
);
CREATE TABLE IF NOT EXISTS job_step (
  id TEXT PRIMARY KEY, job_id TEXT NOT NULL REFERENCES job(id), seq INTEGER NOT NULL,
  key TEXT NOT NULL, label TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'pending',
  started_at TEXT, finished_at TEXT, UNIQUE(job_id, seq)
);
CREATE TABLE IF NOT EXISTS job_log (
  id INTEGER PRIMARY KEY AUTOINCREMENT, job_id TEXT NOT NULL REFERENCES job(id), seq INTEGER NOT NULL,
  stream TEXT NOT NULL, line TEXT NOT NULL, level TEXT, ts TEXT NOT NULL, UNIQUE(job_id, seq)
);
CREATE INDEX IF NOT EXISTS idx_job_log_job ON job_log(job_id);
CREATE INDEX IF NOT EXISTS idx_job_server ON job(server_id);
CREATE TABLE IF NOT EXISTS setting (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS audit_log (
  id TEXT PRIMARY KEY, actor TEXT NOT NULL, action TEXT NOT NULL, target TEXT NOT NULL,
  detail_json TEXT, ts TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS resolve_cache (
  key TEXT PRIMARY KEY, payload TEXT NOT NULL, fetched_at TEXT NOT NULL
);
`;

export function openDb(dataDir: string): Db {
  mkdirSync(dataDir, { recursive: true });
  const file = join(dataDir, 'knoshop.db');
  const sqlite = new Database(file);
  sqlite.pragma('journal_mode = WAL');
  sqlite.pragma('foreign_keys = ON');
  sqlite.pragma('busy_timeout = 5000');
  sqlite.exec(DDL);
  return drizzle(sqlite, { schema });
}

export function toServerInfo(row: typeof server.$inferSelect): ServerInfo {
  return {
    id: row.id,
    name: row.name,
    kind: row.kind as ServerInfo['kind'],
    host: row.host,
    port: row.port,
    username: row.username,
    authType: row.authType as ServerInfo['authType'],
    sudoMode: row.sudoMode as ServerInfo['sudoMode'],
    hostKeyFp: row.hostKeyFp ?? undefined,
    status: row.status as ServerInfo['status'],
    lastCheckedAt: row.lastCheckedAt ?? undefined,
    tags: JSON.parse(row.tags) as string[],
    createdAt: row.createdAt
  };
}

export function toJobInfo(
  row: typeof job.$inferSelect,
  steps: (typeof jobStep.$inferSelect)[]
): JobInfo {
  return {
    id: row.id,
    serverId: row.serverId,
    packCode: row.packCode,
    status: row.status as JobStatus,
    params: JSON.parse(row.paramsJson) as Record<string, unknown>,
    exitCode: row.exitCode ?? undefined,
    error: row.error ?? undefined,
    createdBy: row.createdBy,
    createdAt: row.createdAt,
    startedAt: row.startedAt ?? undefined,
    finishedAt: row.finishedAt ?? undefined,
    steps: steps.map((s) => ({
      id: s.id,
      jobId: s.jobId,
      seq: s.seq,
      key: s.key,
      label: s.label,
      status: s.status as StepStatus,
      startedAt: s.startedAt ?? undefined,
      finishedAt: s.finishedAt ?? undefined
    }))
  };
}

export class Store {
  constructor(public readonly db: Db) {}

  getUserByUsername(username: string) {
    return this.db.select().from(user).where(eq(user.username, username)).get();
  }

  getUserById(id: string) {
    return this.db.select().from(user).where(eq(user.id, id)).get();
  }

  findSession(tokenHash: string) {
    return this.db.select().from(session).where(eq(session.tokenHash, tokenHash)).get();
  }

  listServers(): ServerInfo[] {
    return this.db.select().from(server).orderBy(desc(server.createdAt)).all().map(toServerInfo);
  }

  getServer(id: string) {
    return this.db.select().from(server).where(eq(server.id, id)).get();
  }

  listJobs(limit = 50): JobInfo[] {
    const rows = this.db.select().from(job).orderBy(desc(job.createdAt)).limit(limit).all();
    return rows.map((row) => {
      const steps = this.db.select().from(jobStep).where(eq(jobStep.jobId, row.id)).orderBy(jobStep.seq).all();
      return toJobInfo(row, steps);
    });
  }

  getJob(id: string): JobInfo | undefined {
    const row = this.db.select().from(job).where(eq(job.id, id)).get();
    if (!row) return undefined;
    const steps = this.db.select().from(jobStep).where(eq(jobStep.jobId, id)).orderBy(jobStep.seq).all();
    return toJobInfo(row, steps);
  }

  getLogs(jobId: string, afterSeq = 0, limit = 500): LogEvent[] {
    return this.db.select().from(jobLog)
      .where(and(eq(jobLog.jobId, jobId), gt(jobLog.seq, afterSeq)))
      .orderBy(jobLog.seq)
      .limit(limit)
      .all()
      .map((row) => ({
        seq: row.seq,
        stream: row.stream as LogEvent['stream'],
        line: row.line,
        level: row.level as LogEvent['level'] | undefined,
        ts: row.ts
      }));
  }

  getLastLogSeq(jobId: string): number {
    const row = this.db.select({ seq: jobLog.seq }).from(jobLog)
      .where(eq(jobLog.jobId, jobId))
      .orderBy(desc(jobLog.seq))
      .get();
    return row?.seq ?? 0;
  }

  getSetting(key: string): string | undefined {
    return this.db.select().from(setting).where(eq(setting.key, key)).get()?.value;
  }

  setSetting(key: string, value: string): void {
    this.db.insert(setting).values({ key, value })
      .onConflictDoUpdate({ target: setting.key, set: { value } })
      .run();
  }

  audit(actor: string, action: string, target: string, detail?: Record<string, unknown>): void {
    this.db.insert(auditLog).values({
      id: randomUUID(),
      actor,
      action,
      target,
      detailJson: detail ? JSON.stringify(detail) : null,
      ts: new Date().toISOString()
    }).run();
  }
}
