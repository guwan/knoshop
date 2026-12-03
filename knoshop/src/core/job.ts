import { appendFileSync, mkdirSync, readFileSync, rmSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { eq } from 'drizzle-orm';
import { randomUUID } from 'node:crypto';
import type {
  CreateJobRequest,
  JobInfo,
  LogEvent,
  OsFingerprint,
  StateEvent
} from '@knoshop/contracts';
import type { AppConfig } from '../config.js';
import { AppError } from '../errors.js';
import { logger } from '../logger.js';
import { job, jobLog, jobStep, type Store } from '../store.js';
import type { SecretBox } from '../security.js';
import { Fetcher, scratchDir } from './fetcher.js';
import { Resolver } from './resolver.js';
import { runLocal, type RunningProcess, type RunCallbacks } from './runner.js';
import { runRemote, type SshTarget } from './ssh.js';

export interface JobEvent {
  type: 'log' | 'state';
  jobId: string;
  data: LogEvent | StateEvent;
}

export function localFingerprint(): OsFingerprint {
  const arch = process.arch === 'arm64' ? 'arm64' : 'x86_64';
  try {
    const release = readFileSync('/etc/os-release', 'utf8');
    const family = /^ID="?([^"\n]+)"?/m.exec(release)?.[1] ?? 'unknown';
    const version = /^VERSION_ID="?([^"\n]+)"?/m.exec(release)?.[1] ?? 'unknown';
    return { family, version, arch };
  } catch {
    return { family: 'linux', version: 'unknown', arch };
  }
}

export class JobService {
  private readonly perServer = new Map<string, string>();
  private readonly processes = new Map<string, RunningProcess>();
  private readonly sequences = new Map<string, number>();
  private readonly buffers = new Map<string, LogEvent[]>();
  private readonly listeners = new Set<(event: JobEvent) => void>();
  private readonly fetcher: Fetcher;

  constructor(
    private readonly config: AppConfig,
    private readonly store: Store,
    private readonly resolver: Resolver,
    private readonly box: SecretBox
  ) {
    this.fetcher = new Fetcher(config);
  }

  subscribe(listener: (event: JobEvent) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  list(): JobInfo[] {
    return this.store.listJobs();
  }

  get(id: string): JobInfo | undefined {
    return this.store.getJob(id);
  }

  logs(jobId: string, afterSeq = 0): LogEvent[] {
    return this.store.getLogs(jobId, afterSeq);
  }

  buffer(jobId: string): LogEvent[] {
    return this.buffers.get(jobId) ?? [];
  }

  lastSeq(jobId: string): number {
    return this.sequences.get(jobId) ?? this.store.getLastLogSeq(jobId);
  }

  async create(request: CreateJobRequest, userId: string): Promise<JobInfo> {
    const serverRow = this.store.getServer(request.serverId);
    if (!serverRow) throw new AppError(404, 'KSH-4040', 'server not found', { serverId: request.serverId });

    const active = this.perServer.get(request.serverId);
    if (active && this.get(active)?.status !== 'succeeded' && this.get(active)?.status !== 'failed' && this.get(active)?.status !== 'cancelled') {
      throw new AppError(409, 'KSH-5201', 'another job is already running on this server', { jobId: active });
    }
    if (this.processes.size >= 4) {
      throw new AppError(429, 'KSH-5202', 'global job concurrency limit reached');
    }

    const id = randomUUID();
    const now = new Date().toISOString();
    const overrides = request.overrides ?? {};
    this.store.db.insert(job).values({
      id,
      serverId: request.serverId,
      packCode: request.packCode,
      status: 'queued',
      paramsJson: JSON.stringify({ overrides }),
      createdBy: userId,
      createdAt: now
    }).run();

    this.perServer.set(request.serverId, id);
    this.sequences.set(id, 0);
    this.buffers.set(id, []);
    void this.execute(id, serverRow, request, overrides).catch((error) => {
      this.fail(id, error instanceof Error ? error.message : String(error), 1);
    });
    return this.get(id)!;
  }

  async cancel(jobId: string): Promise<JobInfo> {
    const info = this.get(jobId);
    if (!info) throw new AppError(404, 'KSH-4040', 'job not found');
    if (!['queued', 'running'].includes(info.status)) return info;
    this.processes.get(jobId)?.cancel();
    this.store.db.update(job).set({ status: 'cancelled', finishedAt: new Date().toISOString() }).where(eq(job.id, jobId)).run();
    this.perServer.delete(info.serverId);
    this.emit(jobId, { status: 'cancelled' });
    return this.get(jobId)!;
  }

  private async execute(
    jobId: string,
    serverRow: NonNullable<ReturnType<Store['getServer']>>,
    request: CreateJobRequest,
    overrides: Record<string, string>
  ): Promise<void> {
    const dir = scratchDir(this.config.storage.dataDir, jobId);
    mkdirSync(dir, { recursive: true });
    this.store.db.update(job).set({ status: 'running', startedAt: new Date().toISOString() }).where(eq(job.id, jobId)).run();
    this.emit(jobId, { status: 'running' });

    try {
      const targetFingerprint = serverRow.kind === 'local'
        ? localFingerprint()
        : this.storedFingerprint(serverRow.id) ?? localFingerprint();

      const plan = await this.resolver.resolve(targetFingerprint, request.packCode, overrides);
      const planPath = Fetcher.writePlan(dir, plan);
      const script = this.config.storage.dataDir
        ? await this.fetcher.download(plan.script, dir)
        : '';
      const content = readFileSync(script, 'utf8');

      const env = {
        jobId,
        packCode: request.packCode,
        fingerprint: targetFingerprint,
        planPath: serverRow.kind === 'local' ? planPath : join(dir, 'plan.json'),
        dryRun: false,
        force: false
      };

      const callbacks: RunCallbacks = {
        onLog: (stream, line, level) => this.appendLog(jobId, stream, line, level),
        onStepBegin: (key, label) => {
          const existing = this.store.db.select().from(jobStep).where(eq(jobStep.jobId, jobId)).all();
          this.store.db.insert(jobStep).values({
            id: randomUUID(),
            jobId,
            seq: existing.length + 1,
            key,
            label,
            status: 'running',
            startedAt: new Date().toISOString()
          }).run();
          this.emit(jobId, { status: 'running', step: key, label });
        },
        onStepEnd: (key, result) => {
          const step = this.store.db.select().from(jobStep).where(eq(jobStep.jobId, jobId)).all().find((s) => s.key === key);
          if (step) {
            this.store.db.update(jobStep).set({
              status: result === 'ok' ? 'succeeded' : result === 'skip' ? 'skipped' : 'failed',
              finishedAt: new Date().toISOString()
            }).where(eq(jobStep.id, step.id)).run();
          }
        }
      };

      const running = serverRow.kind === 'local'
        ? runLocal(script, env, callbacks)
        : runRemote(
            this.sshTarget(serverRow),
            this.box,
            { localScript: script, content, plan: readFileSync(planPath, 'utf8') },
            env,
            callbacks,
            `/tmp/knoshop-${jobId}`
          );
      this.processes.set(jobId, running);
      const code = await running.promise;
      this.processes.delete(jobId);

      if (code !== 0) {
        this.fail(jobId, `install script exited with code ${code}`, code);
        return;
      }

      this.store.db.update(job).set({ status: 'succeeded', exitCode: 0, finishedAt: new Date().toISOString() }).where(eq(job.id, jobId)).run();
      rmSync(dir, { recursive: true, force: true });
      this.emit(jobId, { status: 'succeeded' });
      logger.info({ jobId, packCode: request.packCode }, 'job succeeded');
    } catch (error) {
      this.fail(jobId, error instanceof Error ? error.message : String(error), 1);
    } finally {
      this.perServer.delete(request.serverId);
      this.processes.delete(jobId);
    }
  }

  private fail(jobId: string, message: string, exitCode: number): void {
    const info = this.get(jobId);
    if (!info) return;
    this.store.db.update(job).set({
      status: 'failed',
      exitCode,
      error: message,
      finishedAt: new Date().toISOString()
    }).where(eq(job.id, jobId)).run();
    this.perServer.delete(info.serverId);
    this.appendLog(jobId, 'stderr', message, 'error');
    this.emit(jobId, { status: 'failed' });
    logger.error({ jobId, message }, 'job failed');
  }

  private appendLog(
    jobId: string,
    stream: 'stdout' | 'stderr',
    line: string,
    level?: 'info' | 'warn' | 'error'
  ): void {
    const seq = (this.sequences.get(jobId) ?? this.store.getLastLogSeq(jobId)) + 1;
    this.sequences.set(jobId, seq);
    const event: LogEvent = { seq, stream, line, level, ts: new Date().toISOString() };

    const ring = this.buffers.get(jobId) ?? [];
    ring.push(event);
    if (ring.length > 5000) ring.shift();
    this.buffers.set(jobId, ring);

    this.store.db.insert(jobLog).values({
      jobId, seq, stream, line, level: level ?? null, ts: event.ts
    }).run();

    const logFile = join(this.config.storage.dataDir, 'logs', 'jobs', `${jobId}.log`);
    mkdirSync(dirname(logFile), { recursive: true });
    appendFileSync(logFile, `${event.ts} ${stream.toUpperCase()} ${line}\n`);

    this.emit(jobId, event);
  }

  private emit(jobId: string, data: LogEvent | StateEvent): void {
    const event: JobEvent = {
      type: 'seq' in data ? 'log' : 'state',
      jobId,
      data
    };
    for (const listener of this.listeners) listener(event);
  }

  private storedFingerprint(serverId: string): OsFingerprint | undefined {
    const raw = this.store.getSetting(`fingerprint:${serverId}`);
    if (!raw) return undefined;
    try { return JSON.parse(raw) as OsFingerprint; } catch { return undefined; }
  }

  private sshTarget(row: NonNullable<ReturnType<Store['getServer']>>): SshTarget {
    return {
      host: row.host,
      port: row.port,
      username: row.username,
      authType: row.authType as SshTarget['authType'],
      secret: row.secretEnc ?? undefined,
      hostKeyFp: row.hostKeyFp ?? undefined,
      sudoMode: row.sudoMode as SshTarget['sudoMode']
    };
  }
}
