import type { Arch, OsFingerprint, ResolveResponse } from '@knoshop/contracts';
import { eq } from 'drizzle-orm';
import type { AppConfig } from '../config.js';
import { AppError } from '../errors.js';
import { logger } from '../logger.js';
import { resolveCache, type Store } from '../store.js';

interface Entry {
  value: ResolveResponse;
  fetchedAt: number;
}

export class Resolver {
  private readonly memory = new Map<string, Entry>();

  constructor(
    private readonly config: AppConfig,
    private readonly store: Store
  ) {}

  async resolve(
    fingerprint: OsFingerprint,
    packCode: string,
    overrides: Record<string, string> = {}
  ): Promise<ResolveResponse> {
    const key = this.cacheKey(fingerprint, packCode, overrides);
    const ttlMs = this.config.catalog.cacheTtlSeconds * 1000;
    const cached = this.memory.get(key);
    if (cached && Date.now() - cached.fetchedAt < ttlMs) {
      return { ...cached.value, cached: true };
    }

    try {
      const url = new URL('/api/v1/resolve', this.config.catalog.baseUrl);
      url.searchParams.set('osFamily', fingerprint.family);
      url.searchParams.set('osVersion', fingerprint.version);
      url.searchParams.set('arch', fingerprint.arch);
      url.searchParams.set('packCode', packCode);
      if (Object.keys(overrides).length > 0) url.searchParams.set('overrides', JSON.stringify(overrides));

      const response = await fetch(url, {
        headers: { 'X-Api-Key': this.config.catalog.apiKey, Accept: 'application/json' },
        signal: AbortSignal.timeout(this.config.catalog.timeoutMs)
      });
      if (!response.ok) {
        const body = (await response.json().catch(() => ({}))) as { code?: string; message?: string };
        throw new AppError(
          response.status,
          body.code ?? 'KSH-5301',
          body.message ?? `catalog returned ${response.status}`,
          { packCode }
        );
      }
      const value = (await response.json()) as ResolveResponse;
      this.memory.set(key, { value, fetchedAt: Date.now() });
      this.store.db.insert(resolveCache)
        .values({ key, payload: JSON.stringify(value), fetchedAt: new Date().toISOString() })
        .onConflictDoUpdate({ target: resolveCache.key, set: { payload: JSON.stringify(value), fetchedAt: new Date().toISOString() } })
        .run();
      return value;
    } catch (error) {
      logger.warn({ err: error instanceof Error ? error.message : error, key }, 'catalog resolve failed');
      if (this.config.catalog.offlineFallback) {
        const snapshot = this.memory.get(key) ?? this.loadSnapshot(key);
        if (snapshot) return { ...snapshot.value, cached: true };
      }
      if (error instanceof AppError) throw error;
      throw new AppError(503, 'KSH-5301', 'catalog unavailable', { detail: String(error) });
    }
  }

  clear(): void {
    this.memory.clear();
  }

  async listPacks(): Promise<Array<{ code: string; name: string; description?: string }>> {
    try {
      const response = await fetch(new URL('/api/v1/packs', this.config.catalog.baseUrl), {
        headers: { 'X-Api-Key': this.config.catalog.apiKey },
        signal: AbortSignal.timeout(this.config.catalog.timeoutMs)
      });
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      return (await response.json()) as Array<{ code: string; name: string; description?: string }>;
    } catch {
      return [{ code: 'standard', name: '标准 Web 服务包', description: 'nginx + node + npm + java + git' }];
    }
  }

  private loadSnapshot(key: string): Entry | undefined {
    const row = this.store.db.select().from(resolveCache).where(eq(resolveCache.key, key)).get();
    if (!row) return undefined;
    try {
      return { value: JSON.parse(row.payload) as ResolveResponse, fetchedAt: Date.parse(row.fetchedAt) };
    } catch {
      return undefined;
    }
  }

  private cacheKey(fingerprint: OsFingerprint, packCode: string, overrides: Record<string, string>): string {
    const suffix = Object.entries(overrides).sort(([a], [b]) => a.localeCompare(b))
      .map(([k, v]) => `${k}=${v}`).join(',');
    return [
      fingerprint.family.toLowerCase(),
      fingerprint.version,
      normalizeArch(fingerprint.arch),
      packCode.toLowerCase(),
      suffix
    ].join('|');
  }
}

export function normalizeArch(arch: string): Arch {
  if (arch === 'aarch64' || arch === 'arm64') return 'arm64';
  if (arch === 'x86_64' || arch === 'amd64') return 'x86_64';
  return 'any';
}
