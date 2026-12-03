import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import YAML from 'yaml';

export interface AppConfig {
  server: { host: string; port: number; publicUrl: string };
  catalog: {
    baseUrl: string;
    apiKey: string;
    timeoutMs: number;
    cacheTtlSeconds: number;
    offlineFallback: boolean;
  };
  scripts: { baseUrl: string; ref: string; verifySha256: boolean };
  storage: { dataDir: string };
  security: {
    sessionTtlHours: number;
    loginRateLimit: string;
    allowRemoteWithoutTls: boolean;
  };
  dev: boolean;
}

const defaults: AppConfig = {
  server: { host: '0.0.0.0', port: 8899, publicUrl: '' },
  catalog: {
    baseUrl: 'https://catalog.example.com',
    apiKey: '${KSHOP_CATALOG_KEY}',
    timeoutMs: 5000,
    cacheTtlSeconds: 300,
    offlineFallback: true
  },
  scripts: {
    baseUrl: 'https://raw.githubusercontent.com/guwan/knoshop',
    ref: 'v0.4.2',
    verifySha256: true
  },
  storage: { dataDir: process.env.KSHOP_DATA_DIR ?? resolve(process.cwd(), '.data') },
  security: {
    sessionTtlHours: 12,
    loginRateLimit: '10/5m',
    allowRemoteWithoutTls: false
  },
  dev: false
};

function substitute(value: unknown): unknown {
  if (typeof value === 'string') {
    return value.replace(/\$\{([A-Z0-9_]+)(?::([^}]*))?\}/g, (_all, key: string, fallback: string | undefined) =>
      process.env[key] ?? fallback ?? ''
    );
  }
  if (Array.isArray(value)) return value.map(substitute);
  if (value && typeof value === 'object') {
    return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, substitute(v)]));
  }
  return value;
}

function deepMerge<T>(base: T, override: unknown): T {
  if (!override || typeof override !== 'object' || Array.isArray(override)) return base;
  const result = { ...base } as Record<string, unknown>;
  for (const [key, value] of Object.entries(override)) {
    const current = result[key];
    result[key] = current && typeof current === 'object' && !Array.isArray(current)
      ? deepMerge(current, value)
      : value;
  }
  return result as T;
}

export function persistConfig(config: AppConfig, configPath?: string): void {
  const file = configPath ?? process.env.KSHOP_CONFIG ?? resolve(config.storage.dataDir, 'config.yaml');
  const { dev: _dev, ...publicConfig } = config;
  writeFileSync(file, YAML.stringify(publicConfig), { mode: 0o600 });
}

export function loadConfig(configPath?: string, overrides: Partial<AppConfig> = {}): AppConfig {
  const file = configPath ?? process.env.KSHOP_CONFIG ?? resolve(defaults.storage.dataDir, 'config.yaml');
  let parsed: unknown = {};
  if (existsSync(file)) {
    parsed = YAML.parse(readFileSync(file, 'utf8')) ?? {};
  }
  const merged = deepMerge(defaults, substitute(parsed));
  const config = deepMerge(merged, overrides) as AppConfig;
  mkdirSync(config.storage.dataDir, { recursive: true });
  if (!existsSync(file)) {
    writeFileSync(file, YAML.stringify({
      server: config.server,
      catalog: config.catalog,
      scripts: config.scripts,
      storage: config.storage,
      security: config.security
    }), { mode: 0o600 });
  }
  return config;
}
