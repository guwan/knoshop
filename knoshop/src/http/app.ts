import { existsSync, readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import Fastify, { type FastifyInstance } from 'fastify';
import cookie from '@fastify/cookie';
import fastifyStatic from '@fastify/static';
import { KSHOP_ERROR_CODES } from '@knoshop/contracts';
import type { AppConfig } from '../config.js';
import { AppError, sendError } from '../errors.js';
import type { JobService } from '../core/job.js';
import type { Resolver } from '../core/resolver.js';
import type { RateLimiter, SecretBox } from '../security.js';
import { constantTimeEqual } from '../security.js';
import type { Store } from '../store.js';
import { registerRoutes, type RouteContext } from './routes.js';
import { registerSseRoute } from './sse.js';

export interface BuildOptions {
  config: AppConfig;
  store: Store;
  box: SecretBox;
  resolver: Resolver;
  jobs: JobService;
  loginLimiter: RateLimiter;
}

export function buildApp(options: BuildOptions): FastifyInstance {
  const { config, store, box, resolver, jobs, loginLimiter } = options;
  const app = Fastify({ logger: false, bodyLimit: 2 * 1024 * 1024, trustProxy: true });
  const ctx: RouteContext = { config, store, box, resolver, jobs, loginLimiter };

  void app.register(cookie, { secret: undefined });

  app.addHook('onRequest', async (request) => {
    if (!['POST', 'PUT', 'PATCH', 'DELETE'].includes(request.method)) return;
    const path = request.url.split('?')[0] ?? '';
    if (!path.startsWith('/api/')) return;
    if (path === '/api/setup/init' || path === '/api/auth/login') return;
    const fromCookie = request.cookies?.knoshop_csrf;
    const fromHeader = request.headers['x-csrf-token'];
    const header = Array.isArray(fromHeader) ? fromHeader[0] : fromHeader;
    if (!fromCookie || !header || !constantTimeEqual(fromCookie, header)) {
      throw new AppError(403, KSHOP_ERROR_CODES.FORBIDDEN, 'csrf token mismatch');
    }
  });

  registerRoutes(app, ctx);
  registerSseRoute(app, jobs);

  const here = dirname(fileURLToPath(import.meta.url));
  const assetsDir = resolve(here, '../assets/web');
  if (existsSync(assetsDir)) {
    void app.register(fastifyStatic, {
      root: assetsDir,
      prefix: '/',
      wildcard: false,
      decorateReply: false
    });
  }

  app.setNotFoundHandler(async (request, reply) => {
    const path = request.url.split('?')[0] ?? '';
    if (path.startsWith('/api/')) {
      return reply.status(404).send({
        code: KSHOP_ERROR_CODES.NOT_FOUND,
        message: 'endpoint not found',
        details: { path },
        traceId: ''
      });
    }
    const index = join(assetsDir, 'index.html');
    if (existsSync(index)) return reply.type('text/html; charset=utf-8').send(readFileSync(index));
    return reply.type('text/html; charset=utf-8').send(
      '<!doctype html><meta charset="utf-8"><title>knoshop</title><h1>knoshop</h1><p>Web assets are not built. Run <code>pnpm build:knoshop</code>, or open the Vite dev server at http://localhost:5173.</p>'
    );
  });

  app.setErrorHandler((error, _request, reply) => sendError(reply, error));
  return app;
}
