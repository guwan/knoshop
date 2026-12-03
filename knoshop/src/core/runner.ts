import { spawn, type ChildProcess } from 'node:child_process';
import type { OsFingerprint } from '@knoshop/contracts';
import { logger } from '../logger.js';

export interface RunEnvironment {
  jobId: string;
  packCode: string;
  fingerprint: OsFingerprint;
  planPath: string;
  dryRun?: boolean;
  force?: boolean;
}

export interface RunCallbacks {
  onLog: (stream: 'stdout' | 'stderr', line: string, level?: 'info' | 'warn' | 'error') => void;
  onStepBegin: (key: string, label: string) => void;
  onStepEnd: (key: string, result: 'ok' | 'skip' | 'fail') => void;
}

export interface RunningProcess {
  child: ChildProcess;
  promise: Promise<number>;
  cancel: () => void;
}

export function runLocal(scriptPath: string, env: RunEnvironment, callbacks: RunCallbacks): RunningProcess {
  const child = spawn('bash', [scriptPath], {
    env: {
      ...process.env,
      KSHOP_JOB_ID: env.jobId,
      KSHOP_PACK_CODE: env.packCode,
      KSHOP_OS_FAMILY: env.fingerprint.family,
      KSHOP_OS_VERSION: env.fingerprint.version,
      KSHOP_ARCH: env.fingerprint.arch,
      KSHOP_PLAN_FILE: env.planPath,
      KSHOP_DRY_RUN: env.dryRun ? '1' : '0',
      KSHOP_FORCE: env.force ? '1' : '0'
    },
    stdio: ['ignore', 'pipe', 'pipe'],
    detached: true
  });

  const buffers: Record<'stdout' | 'stderr', string> = { stdout: '', stderr: '' };
  const consume = (stream: 'stdout' | 'stderr', chunk: Buffer) => {
    buffers[stream] += chunk.toString('utf8');
    const lines = buffers[stream].split(/\r?\n/);
    buffers[stream] = lines.pop() ?? '';
    for (const raw of lines) handleLine(raw, stream, callbacks);
  };

  child.stdout?.on('data', (chunk: Buffer) => consume('stdout', chunk));
  child.stderr?.on('data', (chunk: Buffer) => consume('stderr', chunk));

  const promise = new Promise<number>((resolve, reject) => {
    child.on('error', reject);
    child.on('close', (code) => {
      for (const [stream, rest] of Object.entries(buffers) as ['stdout' | 'stderr', string][]) {
        if (rest.trim()) handleLine(rest, stream, callbacks);
      }
      resolve(code ?? 1);
    });
  });

  let cancelled = false;
  return {
    child,
    promise,
    cancel: () => {
      if (cancelled || !child.pid) return;
      cancelled = true;
      logger.warn({ jobId: env.jobId }, 'cancelling local job');
      try { process.kill(-child.pid, 'SIGTERM'); } catch { /* already gone */ }
      setTimeout(() => {
        try { process.kill(-child.pid!, 'SIGKILL'); } catch { /* already gone */ }
      }, 10_000).unref();
    }
  };
}

function handleLine(
  raw: string,
  stream: 'stdout' | 'stderr',
  callbacks: RunCallbacks
): void {
  const line = raw.replace(/\x1b\[[0-9;]*m/g, '').trimEnd();
  if (!line) return;

  if (line.startsWith('::knoshop:step:begin:')) {
    const rest = line.slice('::knoshop:step:begin:'.length);
    const separator = rest.indexOf(':');
    callbacks.onStepBegin(
      separator === -1 ? rest : rest.slice(0, separator),
      separator === -1 ? rest : rest.slice(separator + 1)
    );
    return;
  }
  if (line.startsWith('::knoshop:step:end:')) {
    const rest = line.slice('::knoshop:step:end:'.length);
    const separator = rest.lastIndexOf(':');
    callbacks.onStepEnd(
      separator === -1 ? rest : rest.slice(0, separator),
      (separator === -1 ? 'ok' : rest.slice(separator + 1)) as 'ok' | 'skip' | 'fail'
    );
    return;
  }
  if (line.startsWith('::knoshop:log:')) {
    const rest = line.slice('::knoshop:log:'.length);
    const separator = rest.indexOf(':');
    const level = separator === -1 ? 'info' : rest.slice(0, separator);
    const message = separator === -1 ? rest : rest.slice(separator + 1);
    callbacks.onLog(stream, message, ['info', 'warn', 'error'].includes(level) ? level as 'info' | 'warn' | 'error' : 'info');
    return;
  }
  callbacks.onLog(stream, line);
}
