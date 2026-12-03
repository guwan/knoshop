#!/usr/bin/env node
import { createInterface } from 'node:readline/promises';
import { stdin as input, stdout as output } from 'node:process';
import { existsSync } from 'node:fs';
import { eq } from 'drizzle-orm';
import { loadConfig, type AppConfig } from './config.js';
import { logger } from './logger.js';
import { hashPassword } from './security.js';
import { openDb, session, Store, user } from './store.js';
import { Resolver } from './core/resolver.js';
import { JobService } from './core/job.js';
import { createSecretBox, parseRateLimit, RateLimiter } from './security.js';
import { buildApp } from './http/app.js';

const VERSION = '0.1.0';

interface Flags {
  [key: string]: string | boolean | undefined;
}

function parseArgs(args: string[]): { command: string; flags: Flags } {
  const [command = 'serve'] = args;
  const flags: Flags = {};
  for (let i = 1; i < args.length; i += 1) {
    const arg = args[i]!;
    if (!arg.startsWith('--')) continue;
    const key = arg.slice(2);
    const next = args[i + 1];
    if (next && !next.startsWith('--')) {
      flags[key] = next;
      i += 1;
    } else {
      flags[key] = true;
    }
  }
  return { command, flags };
}

function context(config: AppConfig) {
  const db = openDb(config.storage.dataDir);
  const store = new Store(db);
  const box = createSecretBox(config.storage.dataDir);
  const resolver = new Resolver(config, store);
  const jobs = new JobService(config, store, resolver, box);
  const rate = parseRateLimit(config.security.loginRateLimit);
  const loginLimiter = new RateLimiter(rate.limit, rate.windowMs);
  return { db, store, box, resolver, jobs, loginLimiter };
}

async function serve(flags: Flags): Promise<void> {
  const config = loadConfig(typeof flags.config === 'string' ? flags.config : undefined, {
    dev: Boolean(flags.dev),
    server: {
      host: typeof flags.host === 'string' ? flags.host : '0.0.0.0',
      port: typeof flags.port === 'string' ? Number(flags.port) : 8899,
      publicUrl: ''
    }
  });
  const app = buildApp({ config, ...context(config) });
  await app.listen({ host: config.server.host, port: config.server.port });
  logger.info({ port: config.server.port, dev: config.dev }, 'knoshop listening');
}

async function install(flags: Flags): Promise<void> {
  const config = loadConfig();
  const { store, jobs } = context(config);
  const admin = store.db.select().from(user).all()[0];
  if (!admin) {
    console.error('knoshop is not initialized. Open the web console first.');
    process.exitCode = 3;
    return;
  }
  const packCode = typeof flags.pack === 'string' ? flags.pack : 'standard';
  const serverId = typeof flags.server === 'string' ? flags.server : 'local';
  const job = await jobs.create({ serverId, packCode }, admin.id);
  console.log(`job ${job.id} queued (status=${job.status})`);
}

async function doctor(flags: Flags): Promise<void> {
  const config = loadConfig(typeof flags.config === 'string' ? flags.config : undefined);
  const problems: string[] = [];
  if (process.platform !== 'linux') problems.push('Linux is required for service packs');
  if (process.getuid?.() !== 0) problems.push('root privileges are required for installation');
  if (!existsSync('/etc/systemd/system')) problems.push('systemd is not available');
  if (!existsSync(config.storage.dataDir)) problems.push(`data directory missing: ${config.storage.dataDir}`);

  try {
    const response = await fetch(new URL('/actuator/health', config.catalog.baseUrl), {
      signal: AbortSignal.timeout(config.catalog.timeoutMs)
    });
    if (!response.ok) problems.push(`catalog health returned ${response.status}`);
  } catch {
    problems.push(`catalog unreachable: ${config.catalog.baseUrl}`);
  }

  if (problems.length === 0) console.log('doctor: all checks passed');
  else {
    console.log('doctor: problems found');
    for (const problem of problems) console.log(`  - ${problem}`);
    process.exitCode = 4;
  }
}

async function resetPassword(): Promise<void> {
  const config = loadConfig();
  const { store } = context(config);
  const admin = store.db.select().from(user).all()[0];
  if (!admin) {
    console.error('no admin account found');
    process.exitCode = 3;
    return;
  }
  const rl = createInterface({ input, output });
  const password = await rl.question('new password (min 10 chars): ');
  const confirm = await rl.question('confirm password: ');
  rl.close();
  if (password.length < 10 || password !== confirm) {
    console.error('password too short or confirmation mismatch');
    process.exitCode = 2;
    return;
  }
  store.db.update(user).set({ passwordHash: await hashPassword(password) }).where(eq(user.id, admin.id)).run();
  store.db.delete(session).where(eq(session.userId, admin.id)).run();
  console.log('password updated; all sessions invalidated');
}

function usage(): void {
  console.log(`knoshop ${VERSION}
Usage:
  knoshop serve [--config <path>] [--port <n>] [--host <addr>] [--dev]
  knoshop install --pack <code> [--server local|<id>] [--yes]
  knoshop doctor
  knoshop reset-password
  knoshop version`);
}

async function main(): Promise<void> {
  const { command, flags } = parseArgs(process.argv.slice(2));
  switch (command) {
    case 'serve': await serve(flags); break;
    case 'install': await install(flags); break;
    case 'doctor': await doctor(flags); break;
    case 'reset-password': await resetPassword(); break;
    case 'version': console.log(VERSION); break;
    case 'help': case '--help': case '-h': usage(); break;
    default:
      console.error(`unknown command: ${command}`);
      usage();
      process.exitCode = 2;
  }
}

main().catch((error) => {
  logger.error({ err: error instanceof Error ? error.message : error }, 'cli failed');
  process.exitCode = 1;
});
