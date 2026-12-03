import { createHash } from 'node:crypto';
import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import type { ResolvedScript } from '@knoshop/contracts';
import type { AppConfig } from '../config.js';
import { AppError } from '../errors.js';
import { logger } from '../logger.js';

export class Fetcher {
  constructor(private readonly config: AppConfig) {}

  async download(script: ResolvedScript, destDir: string, fileName = 'install.sh'): Promise<string> {
    const base = this.config.scripts.baseUrl.replace(/\/+$/, '');
    const ref = encodeURIComponent(script.ref);
    const path = script.path.replace(/^\/+/, '');
    const url = `${base}/${ref}/${path}`;

    logger.info({ url, ref }, 'fetching pack script');
    const response = await fetch(url, { signal: AbortSignal.timeout(30_000) });
    if (!response.ok) {
      throw new AppError(502, 'KSH-4511', `script download failed: HTTP ${response.status}`, { url });
    }
    const buffer = Buffer.from(await response.arrayBuffer());

    if (this.config.scripts.verifySha256) {
      const actual = createHash('sha256').update(buffer).digest('hex');
      if (actual.toLowerCase() !== script.sha256.toLowerCase()) {
        throw new AppError(500, 'KSH-4512', 'script checksum mismatch', {
          expected: script.sha256,
          actual,
          url
        });
      }
    }

    mkdirSync(destDir, { recursive: true });
    const target = join(destDir, fileName);
    writeFileSync(target, buffer, { mode: 0o700 });
    return target;
  }

  static writePlan(destDir: string, payload: unknown): string {
    mkdirSync(destDir, { recursive: true });
    const file = join(destDir, 'plan.json');
    writeFileSync(file, JSON.stringify(payload, null, 2), { mode: 0o600 });
    return file;
  }
}

export function scratchDir(dataDir: string, jobId: string): string {
  return join(dataDir, 'jobs', jobId);
}

export function ensureDir(path: string): void {
  mkdirSync(dirname(path), { recursive: true });
}
