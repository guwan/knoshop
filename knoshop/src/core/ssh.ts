import { createHash } from 'node:crypto';
import { Client, type ConnectConfig } from 'ssh2';
import type { OsFingerprint, ServerInfo, TestServerResult } from '@knoshop/contracts';
import type { SecretBox } from '../security.js';
import type { RunEnvironment, RunCallbacks, RunningProcess } from './runner.js';
import { AppError } from '../errors.js';
import { logger } from '../logger.js';

export interface SshTarget {
  host: string;
  port: number;
  username: string;
  authType: ServerInfo['authType'];
  secret?: string;
  hostKeyFp?: string;
  sudoMode: ServerInfo['sudoMode'];
}

function fingerprint(key: Buffer): string {
  return `SHA256:${createHash('sha256').update(key).digest('base64')}`;
}

function connectConfig(target: SshTarget, onKey: (fp: string) => void): ConnectConfig {
  let seen = false;
  return {
    host: target.host,
    port: target.port,
    username: target.username,
    password: target.authType === 'password' ? target.secret : undefined,
    privateKey: target.authType === 'privateKey' ? target.secret : undefined,
    algorithms: {
      serverHostKey: ['ssh-ed25519', 'rsa-sha2-512', 'rsa-sha2-256']
    },
    hostVerifier: (key: Buffer) => {
      const fp = fingerprint(key);
      seen = true;
      onKey(fp);
      if (!target.hostKeyFp) return true;
      const expected = target.hostKeyFp.replace(/^SHA256:/, '');
      return fp.replace(/^SHA256:/, '') === expected;
    },
    readyTimeout: 10_000
  } as ConnectConfig & { hostVerifier: (key: Buffer) => boolean };
}

function openClient(target: SshTarget): Promise<{ client: Client; hostKeyFp: string; seen: boolean }> {
  return new Promise((resolve, reject) => {
    const client = new Client();
    let fp = '';
    let seen = false;
    client.on('hostkeys', () => { /* informational */ });
    client.on('ready', () => resolve({ client, hostKeyFp: fp, seen }));
    client.on('error', (error) => {
      if (seen && target.hostKeyFp && fp.replace(/^SHA256:/, '') !== target.hostKeyFp.replace(/^SHA256:/, '')) {
        reject(new AppError(403, 'KSH-3202', 'remote host key fingerprint changed', {
          expected: target.hostKeyFp,
          actual: fp
        }));
        return;
      }
      reject(new AppError(502, 'KSH-3201', `ssh connection failed: ${error.message}`, { host: target.host }));
    });
    const config = connectConfig(target, (value) => { fp = value; seen = true; });
    // hostVerifier 在密钥交换阶段调用；若指纹不匹配，ssh2 会以错误结束，上面的判断负责转换错误码。
    client.connect(config);
  });
}

export async function testSshConnection(
  target: SshTarget,
  box: SecretBox
): Promise<TestServerResult> {
  const started = Date.now();
  let hostKeyFp = '';
  try {
    const resolved: SshTarget = { ...target, secret: target.secret ? box.decrypt(target.secret) : undefined };
    const { client, hostKeyFp: fp } = await openClient(resolved);
    hostKeyFp = fp;
    const fingerprintResult = await execOnce(client, '. /etc/os-release && printf "%s|%s" "$ID" "$VERSION_ID"; printf "|"; uname -m; printf "|"; command -v sudo >/dev/null && echo yes || echo no');
    client.end();
    const [family, version, arch, sudo] = fingerprintResult.stdout.trim().split('|');
    return {
      ok: true,
      latencyMs: Date.now() - started,
      fingerprint: {
        family: family ?? 'unknown',
        version: version ?? 'unknown',
        arch: arch === 'aarch64' ? 'arm64' : arch ?? 'x86_64'
      },
      hostKeyFp: fp,
      sudoAvailable: sudo === 'yes'
    };
  } catch (error) {
    return {
      ok: false,
      latencyMs: Date.now() - started,
      hostKeyFp,
      sudoAvailable: false,
      error: error instanceof Error ? error.message : String(error)
    };
  }
}

function execOnce(client: Client, command: string): Promise<{ stdout: string; stderr: string; code: number }> {
  return new Promise((resolve, reject) => {
    client.exec(command, (error, stream) => {
      if (error) { reject(error); return; }
      let stdout = '';
      let stderr = '';
      stream.on('data', (chunk: Buffer) => { stdout += chunk.toString(); });
      stream.stderr.on('data', (chunk: Buffer) => { stderr += chunk.toString(); });
      stream.on('close', (code: number) => resolve({ stdout, stderr, code }));
    });
  });
}

export interface RemoteRunFiles {
  localScript: string;
  content: string;
  plan: string;
}

export function runRemote(
  target: SshTarget,
  box: SecretBox,
  files: RemoteRunFiles,
  env: RunEnvironment,
  callbacks: RunCallbacks,
  remoteDir: string
): RunningProcess {
  let client: Client | undefined;
  let cancelled = false;

  const promise = (async () => {
    const resolved: SshTarget = { ...target, secret: target.secret ? box.decrypt(target.secret) : undefined };
    const opened = await openClient(resolved);
    client = opened.client;

    const sftp = await new Promise<import('ssh2').SFTPWrapper>((resolve, reject) => {
      opened.client.sftp((error, wrapper) => error ? reject(error) : resolve(wrapper));
    });
    const upload = (name: string, content: string, mode: number) =>
      new Promise<void>((resolve, reject) => {
        sftp.mkdir(remoteDir, () => {
          sftp.writeFile(`${remoteDir}/${name}`, content, { mode }, (error) => error ? reject(error) : resolve());
        });
      });

    await upload('install.sh', files.content, 0o700);
    await upload('plan.json', files.plan, 0o600);
    const runScript = [
      '#!/usr/bin/env bash',
      'set -Eeuo pipefail',
      `cd ${JSON.stringify(remoteDir)}`,
      `export KSHOP_JOB_ID=${JSON.stringify(env.jobId)}`,
      `export KSHOP_PACK_CODE=${JSON.stringify(env.packCode)}`,
      'export KSHOP_PLAN_FILE=./plan.json',
      `export KSHOP_OS_FAMILY=${JSON.stringify(env.fingerprint.family)}`,
      `export KSHOP_OS_VERSION=${JSON.stringify(env.fingerprint.version)}`,
      `export KSHOP_ARCH=${JSON.stringify(env.fingerprint.arch)}`,
      `export KSHOP_DRY_RUN=${env.dryRun ? '1' : '0'}`,
      `export KSHOP_FORCE=${env.force ? '1' : '0'}`,
      target.sudoMode === 'password' ? 'exec sudo -S bash ./install.sh' : 'exec sudo -n bash ./install.sh'
    ].join('\n') + '\n';
    await upload('run.sh', runScript, 0o700);
    sftp.end();

    return await new Promise<number>((resolve, reject) => {
      opened.client.exec(`bash ${remoteDir}/run.sh`, (error, stream) => {
        if (error) { reject(error); return; }
        let stdout = '';
        let stderr = '';
        const parse = (streamName: 'stdout' | 'stderr', chunk: Buffer) => {
          const text = chunk.toString('utf8');
          const bufferKey = streamName as 'stdout' | 'stderr';
          (bufferKey === 'stdout' ? stdout : stderr);
          const combined = (bufferKey === 'stdout' ? stdout : stderr) + text;
          if (bufferKey === 'stdout') stdout = combined; else stderr = combined;
          const lines = combined.split(/\r?\n/);
          const rest = lines.pop() ?? '';
          if (bufferKey === 'stdout') stdout = rest; else stderr = rest;
          for (const line of lines) parseLine(line, streamName, callbacks);
        };
        stream.on('data', (chunk: Buffer) => parse('stdout', chunk));
        stream.stderr.on('data', (chunk: Buffer) => parse('stderr', chunk));
        stream.on('close', (code: number) => {
          for (const line of stdout.split(/\r?\n/)) if (line) parseLine(line, 'stdout', callbacks);
          for (const line of stderr.split(/\r?\n/)) if (line) parseLine(line, 'stderr', callbacks);
          logger.info({ jobId: env.jobId, code }, 'remote job finished');
          resolve(code);
        });
      });
    });
  })();

  return {
    child: client as unknown as RunningProcess['child'],
    promise,
    cancel: () => {
      if (cancelled) return;
      cancelled = true;
      client?.exec('pkill -f knoshop-remote 2>/dev/null || true', () => undefined);
      client?.end();
    }
  };
}

function parseLine(line: string, stream: 'stdout' | 'stderr', callbacks: RunCallbacks): void {
  const trimmed = line.trimEnd();
  if (!trimmed) return;
  if (trimmed.startsWith('::knoshop:step:begin:')) {
    const rest = trimmed.slice('::knoshop:step:begin:'.length);
    const at = rest.indexOf(':');
    callbacks.onStepBegin(at === -1 ? rest : rest.slice(0, at), at === -1 ? rest : rest.slice(at + 1));
  } else if (trimmed.startsWith('::knoshop:step:end:')) {
    const rest = trimmed.slice('::knoshop:step:end:'.length);
    const at = rest.lastIndexOf(':');
    callbacks.onStepEnd(at === -1 ? rest : rest.slice(0, at), (at === -1 ? 'ok' : rest.slice(at + 1)) as 'ok' | 'skip' | 'fail');
  } else if (trimmed.startsWith('::knoshop:log:')) {
    const rest = trimmed.slice('::knoshop:log:'.length);
    const at = rest.indexOf(':');
    callbacks.onLog(stream, at === -1 ? rest : rest.slice(at + 1), at === -1 ? 'info' : rest.slice(0, at) as 'info' | 'warn' | 'error');
  } else {
    callbacks.onLog(stream, trimmed);
  }
}
