import { existsSync, readFileSync, unlinkSync } from 'node:fs';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';
import { eq } from 'drizzle-orm';
import type { FastifyInstance, FastifyRequest, FastifyReply } from 'fastify';
import { z } from 'zod';
import {
  KSHOP_ERROR_CODES,
  type AppSettings,
  type CreateJobRequest,
  type CreateServerRequest,
  type CurrentUser,
  type OsFingerprint,
  type PackDetail,
  type PackSummary,
  type ServerInfo,
  type SystemInfo,
  type TestServerResult
} from '@knoshop/contracts';
import type { AppConfig } from '../config.js';
import { persistConfig } from '../config.js';
import { AppError } from '../errors.js';
import { logger } from '../logger.js';
import {
  constantTimeEqual,
  hashPassword,
  newToken,
  parseRateLimit,
  type RateLimiter,
  type SecretBox,
  tokenHash,
  verifyPassword
} from '../security.js';
import { server, session, user, type Store } from '../store.js';
import { localFingerprint, type JobService } from '../core/job.js';
import type { Resolver } from '../core/resolver.js';
import { testSshConnection } from '../core/ssh.js';

declare module 'fastify' {
  interface FastifyRequest {
    currentUser?: CurrentUser;
  }
}

export interface RouteContext {
  config: AppConfig;
  store: Store;
  box: SecretBox;
  resolver: Resolver;
  jobs: JobService;
  loginLimiter: RateLimiter;
}

const initSchema = z.object({
  username: z.string().min(3).max(64),
  password: z.string().min(10).max(256),
  token: z.string().optional()
});
const loginSchema = z.object({ username: z.string(), password: z.string(), remember: z.boolean().optional() });
const serverSchema = z.object({
  name: z.string().min(1).max(128),
  kind: z.enum(['local', 'ssh']),
  host: z.string().max(255).optional(),
  port: z.number().int().min(1).max(65535).optional(),
  username: z.string().max(128).optional(),
  authType: z.enum(['none', 'password', 'privateKey']).optional(),
  secret: z.string().optional(),
  sudoMode: z.enum(['none', 'nopasswd', 'password']).optional(),
  hostKeyFp: z.string().optional(),
  tags: z.array(z.string()).optional()
});
const jobSchema = z.object({
  serverId: z.string().min(1),
  packCode: z.string().min(1),
  overrides: z.record(z.string(), z.string()).optional()
});

function parse<T>(schema: z.ZodType<T>, input: unknown): T {
  const result = schema.safeParse(input);
  if (!result.success) {
    throw new AppError(422, KSHOP_ERROR_CODES.VALIDATION, 'invalid request', {
      issues: result.error.issues.map((issue) => ({ path: issue.path.join('.'), message: issue.message }))
    });
  }
  return result.data;
}

function requireUser(request: FastifyRequest): CurrentUser {
  if (!request.currentUser) throw new AppError(401, KSHOP_ERROR_CODES.UNAUTHORIZED, 'authentication required');
  return request.currentUser;
}

function isInitialized(ctx: RouteContext): boolean {
  return ctx.store.db.select().from(user).all().length > 0;
}

function setSessionCookies(reply: FastifyReply, token: string, csrf: string, hours: number, secure: boolean): void {
  const maxAge = hours * 3600;
  reply.setCookie('knoshop_session', token, {
    httpOnly: true, secure, sameSite: 'strict', path: '/', maxAge
  });
  reply.setCookie('knoshop_csrf', csrf, {
    httpOnly: false, secure, sameSite: 'strict', path: '/', maxAge
  });
}

function createSession(ctx: RouteContext, userId: string, request: FastifyRequest, reply: FastifyReply): void {
  const token = newToken();
  const csrf = newToken();
  ctx.store.db.insert(session).values({
    id: randomUUID(),
    userId,
    tokenHash: tokenHash(token),
    expiresAt: new Date(Date.now() + ctx.config.security.sessionTtlHours * 3600_000).toISOString(),
    ip: request.ip,
    ua: request.headers['user-agent'] ?? ''
  }).run();
  setSessionCookies(reply, token, csrf, ctx.config.security.sessionTtlHours, !ctx.config.dev);
}

export function registerRoutes(app: FastifyInstance, ctx: RouteContext): void {
  const { config, store, box, resolver, jobs, loginLimiter } = ctx;

  app.addHook('onRequest', async (request) => {
    const path = request.url.split('?')[0] ?? '';
    if (!path.startsWith('/api/')) return;

    const token = request.cookies?.knoshop_session;
    if (token) {
      const row = store.findSession(tokenHash(token));
      if (row && Date.parse(row.expiresAt) > Date.now()) {
        const found = store.getUserById(row.userId);
        if (found) {
          request.currentUser = {
            id: found.id,
            username: found.username,
            role: found.role,
            createdAt: found.createdAt
          };
        }
      }
    }
  });

  // ---------- setup ----------
  app.get('/api/setup/status', async () => ({ initialized: isInitialized(ctx) }));

  app.post('/api/setup/init', async (request, reply) => {
    if (isInitialized(ctx)) throw new AppError(403, KSHOP_ERROR_CODES.FORBIDDEN, 'already initialized');
    const body = parse(initSchema, request.body);

    const tokenFile = join(config.storage.dataDir, 'first-run.token');
    if (existsSync(tokenFile)) {
      const expected = readFileSync(tokenFile, 'utf8').trim();
      if (!body.token || !constantTimeEqual(body.token, expected)) {
        throw new AppError(403, KSHOP_ERROR_CODES.FORBIDDEN, 'invalid one-time initialization token');
      }
    }

    const id = randomUUID();
    const createdAt = new Date().toISOString();
    store.db.insert(user).values({
      id,
      username: body.username,
      passwordHash: await hashPassword(body.password),
      role: 'admin',
      createdAt
    }).run();
    if (existsSync(tokenFile)) unlinkSync(tokenFile);
    createSession(ctx, id, request, reply);
    store.audit(body.username, 'setup-init', 'user', { username: body.username });
    return { id, username: body.username, role: 'admin', createdAt } satisfies CurrentUser;
  });

  // ---------- auth ----------
  app.post('/api/auth/login', async (request, reply) => {
    const body = parse(loginSchema, request.body);
    if (!loginLimiter.check(request.ip)) {
      throw new AppError(429, KSHOP_ERROR_CODES.RATE_LIMITED, 'too many login attempts', {
        retryAfterSeconds: Math.ceil(parseRateLimit(config.security.loginRateLimit).windowMs / 1000)
      });
    }
    const found = store.getUserByUsername(body.username);
    if (!found || !(await verifyPassword(found.passwordHash, body.password))) {
      throw new AppError(401, KSHOP_ERROR_CODES.UNAUTHORIZED, 'invalid username or password', {
        remaining: loginLimiter.remaining(request.ip)
      });
    }
    createSession(ctx, found.id, request, reply);
    store.audit(found.username, 'login', 'auth', { ip: request.ip });
    return { id: found.id, username: found.username, role: found.role, createdAt: found.createdAt } satisfies CurrentUser;
  });

  app.post('/api/auth/logout', async (request, reply) => {
    const token = request.cookies?.knoshop_session;
    if (token) store.db.delete(session).where(eq(session.tokenHash, tokenHash(token))).run();
    reply.clearCookie('knoshop_session', { path: '/' });
    reply.clearCookie('knoshop_csrf', { path: '/' });
    return { ok: true };
  });

  app.get('/api/auth/me', async (request) => requireUser(request));

  app.post('/api/auth/password', async (request) => {
    const current = requireUser(request);
    const body = parse(z.object({ currentPassword: z.string(), newPassword: z.string().min(10) }), request.body);
    const found = store.getUserById(current.id)!;
    if (!(await verifyPassword(found.passwordHash, body.currentPassword))) {
      throw new AppError(401, KSHOP_ERROR_CODES.UNAUTHORIZED, 'current password is incorrect');
    }
    store.db.update(user).set({ passwordHash: await hashPassword(body.newPassword) }).where(eq(user.id, current.id)).run();
    store.db.delete(session).where(eq(session.userId, current.id)).run();
    store.audit(current.username, 'change-password', 'auth');
    return { ok: true };
  });

  // ---------- servers ----------
  app.get('/api/servers', async () => store.listServers());

  app.post('/api/servers', async (request) => {
    const actor = requireUser(request);
    const body = parse(serverSchema, request.body) as CreateServerRequest;
    const id = randomUUID();
    const secretEnc = body.secret ? box.encrypt(body.secret) : null;
    store.db.insert(server).values({
      id,
      name: body.name,
      kind: body.kind,
      host: body.host ?? '',
      port: body.port ?? (body.kind === 'local' ? 0 : 22),
      username: body.username ?? '',
      authType: body.authType ?? (body.kind === 'local' ? 'none' : 'privateKey'),
      secretEnc,
      sudoMode: body.sudoMode ?? 'nopasswd',
      hostKeyFp: body.hostKeyFp ?? null,
      status: 'unknown',
      tags: JSON.stringify(body.tags ?? []),
      createdAt: new Date().toISOString()
    }).run();
    store.audit(actor.username, 'create-server', id, { name: body.name, kind: body.kind });
    return store.listServers().find((s) => s.id === id)!;
  });

  app.patch('/api/servers/:id', async (request) => {
    const actor = requireUser(request);
    const { id } = request.params as { id: string };
    const existing = store.getServer(id);
    if (!existing) throw new AppError(404, 'KSH-4040', 'server not found');
    const body = parse(serverSchema.partial(), request.body);
    store.db.update(server).set({
      name: body.name ?? existing.name,
      host: body.host ?? existing.host,
      port: body.port ?? existing.port,
      username: body.username ?? existing.username,
      authType: body.authType ?? existing.authType,
      secretEnc: body.secret ? box.encrypt(body.secret) : existing.secretEnc,
      sudoMode: body.sudoMode ?? existing.sudoMode,
      hostKeyFp: body.hostKeyFp ?? existing.hostKeyFp,
      tags: body.tags ? JSON.stringify(body.tags) : existing.tags
    }).where(eq(server.id, id)).run();
    store.audit(actor.username, 'update-server', id);
    return store.listServers().find((s) => s.id === id)!;
  });

  app.delete('/api/servers/:id', async (request) => {
    const actor = requireUser(request);
    const { id } = request.params as { id: string };
    const existing = store.getServer(id);
    if (!existing) throw new AppError(404, 'KSH-4040', 'server not found');
    if (existing.kind === 'local') throw new AppError(400, 'KSH-4220', 'local server cannot be deleted');
    store.db.delete(server).where(eq(server.id, id)).run();
    store.audit(actor.username, 'delete-server', id);
    return { ok: true };
  });

  app.post('/api/servers/:id/test', async (request) => {
    const { id } = request.params as { id: string };
    const row = store.getServer(id);
    if (!row) throw new AppError(404, 'KSH-4040', 'server not found');
    let result: TestServerResult;
    if (row.kind === 'local') {
      result = {
        ok: true,
        latencyMs: 0,
        fingerprint: localFingerprint(),
        hostKeyFp: undefined,
        sudoAvailable: process.getuid?.() === 0
      };
    } else {
      result = await testSshConnection({
        host: row.host,
        port: row.port,
        username: row.username,
        authType: row.authType as ServerInfo['authType'],
        secret: row.secretEnc ?? undefined,
        hostKeyFp: row.hostKeyFp ?? undefined,
        sudoMode: row.sudoMode as ServerInfo['sudoMode']
      }, box);
    }
    store.db.update(server).set({
      status: result.ok ? 'online' : 'offline',
      lastCheckedAt: new Date().toISOString(),
      hostKeyFp: result.hostKeyFp ?? row.hostKeyFp
    }).where(eq(server.id, id)).run();
    if (result.fingerprint) {
      store.setSetting(`fingerprint:${id}`, JSON.stringify(result.fingerprint));
    }
    return result;
  });

  // ---------- packs ----------
  app.get('/api/packs', async (request) => {
    const serverId = (request.query as { serverId?: string }).serverId ?? 'local';
    const fingerprint = await fingerprintFor(store, serverId);
    const packs = await resolver.listPacks();
    const result: PackSummary[] = [];
    for (const pack of packs) {
      try {
        const resolved = await resolver.resolve(fingerprint, pack.code);
        result.push({ code: pack.code, name: pack.name, description: pack.description ?? resolved.pack.description, items: resolved.items });
      } catch (error) {
        logger.warn({ pack: pack.code, err: String(error) }, 'pack resolve failed');
        result.push({ code: pack.code, name: pack.name, description: pack.description, items: [], unresolved: true });
      }
    }
    return result;
  });

  app.get('/api/packs/:code', async (request) => {
    const { code } = request.params as { code: string };
    const serverId = (request.query as { serverId?: string }).serverId ?? 'local';
    const fingerprint = await fingerprintFor(store, serverId);
    const resolved = await resolver.resolve(fingerprint, code);
    return {
      code: resolved.pack.code,
      name: resolved.pack.name,
      description: resolved.pack.description,
      items: resolved.items,
      script: resolved.script,
      os: resolved.os
    } satisfies PackDetail;
  });

  // ---------- jobs ----------
  app.post('/api/jobs', async (request) => {
    const actor = requireUser(request);
    const body = parse(jobSchema, request.body) as CreateJobRequest;
    return jobs.create(body, actor.id);
  });

  app.get('/api/jobs', async () => jobs.list());

  app.get('/api/jobs/:id', async (request) => {
    const { id } = request.params as { id: string };
    const info = jobs.get(id);
    if (!info) throw new AppError(404, 'KSH-4040', 'job not found');
    return info;
  });

  app.get('/api/jobs/:id/logs', async (request) => {
    const { id } = request.params as { id: string };
    const after = Number((request.query as { after?: string }).after ?? 0) || 0;
    return jobs.logs(id, after);
  });

  app.post('/api/jobs/:id/cancel', async (request) => {
    requireUser(request);
    const { id } = request.params as { id: string };
    return jobs.cancel(id);
  });

  // ---------- system & settings ----------
  app.get('/api/system/info', async (): Promise<SystemInfo> => ({
    ...localFingerprint(),
    hostname: process.env.HOSTNAME ?? 'localhost',
    knoshopVersion: '0.1.0',
    port: config.server.port,
    uptimeSeconds: Math.floor(process.uptime())
  }));

  app.get('/api/settings', async (): Promise<AppSettings> => ({
    server: config.server,
    catalog: {
      baseUrl: config.catalog.baseUrl,
      timeoutMs: config.catalog.timeoutMs,
      cacheTtlSeconds: config.catalog.cacheTtlSeconds,
      offlineFallback: config.catalog.offlineFallback
    },
    scripts: config.scripts,
    security: config.security
  }));

  app.patch('/api/settings', async (request) => {
    const actor = requireUser(request);
    const body = parse(z.object({
      port: z.number().int().min(1).max(65535).optional(),
      catalogBaseUrl: z.string().url().optional(),
      cacheTtlSeconds: z.number().int().min(0).optional(),
      sessionTtlHours: z.number().int().min(1).max(720).optional(),
      allowRemoteWithoutTls: z.boolean().optional()
    }), request.body);
    if (body.port) config.server.port = body.port;
    if (body.catalogBaseUrl) config.catalog.baseUrl = body.catalogBaseUrl;
    if (body.cacheTtlSeconds !== undefined) config.catalog.cacheTtlSeconds = body.cacheTtlSeconds;
    if (body.sessionTtlHours) config.security.sessionTtlHours = body.sessionTtlHours;
    if (body.allowRemoteWithoutTls !== undefined) config.security.allowRemoteWithoutTls = body.allowRemoteWithoutTls;
    persistConfig(config);
    resolver.clear();
    store.audit(actor.username, 'update-settings', 'settings', body);
    return { ok: true, restartRequired: body.port !== undefined };
  });
}

async function fingerprintFor(store: Store, serverId: string): Promise<OsFingerprint> {
  if (serverId === 'local') return localFingerprint();
  const row = store.getServer(serverId);
  if (!row) throw new AppError(404, 'KSH-4040', 'server not found', { serverId });
  const raw = store.getSetting(`fingerprint:${serverId}`);
  if (!raw) throw new AppError(422, 'KSH-4220', 'server has not been tested yet', { serverId });
  return JSON.parse(raw) as OsFingerprint;
}
