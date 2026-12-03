const ACCESS_KEY = 'knshop-admin-access';
const REFRESH_KEY = 'knshop-admin-refresh';

export class AdminRequestError extends Error {
  constructor(public readonly code: string, message: string, public readonly status: number) {
    super(message);
  }
}

export interface OsReleaseRow {
  id?: string; family: string; version: string; arch: string; codename?: string; eolDate?: string; enabled: boolean;
}
export interface SoftwareVersionRow {
  id?: string; softwareKey: string; osReleaseId: string; version: string; method: string; source: string;
  packageName?: string; vendor?: string; notes?: string; published: boolean;
}
export interface ScriptRow { repo: string; ref: string; path: string; sha256: string; publishedAt?: string }
export interface AuditRow { id: string; operator: string; action: string; target: string; beforeJson?: string; afterJson?: string; ts: string }

export function isLoggedIn(): boolean {
  return Boolean(localStorage.getItem(ACCESS_KEY));
}

export function setTokens(access: string, refresh: string): void {
  localStorage.setItem(ACCESS_KEY, access);
  localStorage.setItem(REFRESH_KEY, refresh);
}

export function clearTokens(): void {
  localStorage.removeItem(ACCESS_KEY);
  localStorage.removeItem(REFRESH_KEY);
}

async function raw(path: string, init: RequestInit = {}, authenticated = true): Promise<Response> {
  const headers: Record<string, string> = { 'Content-Type': 'application/json', ...(init.headers as Record<string, string> ?? {}) };
  if (authenticated) {
    const token = localStorage.getItem(ACCESS_KEY);
    if (token) headers.Authorization = `Bearer ${token}`;
  }
  return fetch(`/api/v1${path}`, { ...init, headers });
}

async function request<T>(path: string, init: RequestInit = {}, authenticated = true): Promise<T> {
  let response = await raw(path, init, authenticated);
  if (response.status === 401 && authenticated) {
    const refresh = localStorage.getItem(REFRESH_KEY);
    if (refresh) {
      const renewed = await fetch('/api/v1/admin/auth/refresh', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ refreshToken: refresh })
      });
      if (renewed.ok) {
        const tokens = await renewed.json() as { accessToken: string; refreshToken: string };
        setTokens(tokens.accessToken, tokens.refreshToken);
        response = await raw(path, init, authenticated);
      }
    }
  }
  if (!response.ok) {
    const body = await response.json().catch(() => ({})) as { code?: string; message?: string };
    if (response.status === 401) clearTokens();
    throw new AdminRequestError(body.code ?? 'KSH-5000', body.message ?? `HTTP ${response.status}`, response.status);
  }
  return response.json() as Promise<T>;
}

function jsonBody(data: unknown): RequestInit {
  return { method: 'POST', body: JSON.stringify(data) };
}

export const adminApi = {
  login: async (username: string, password: string) => {
    const tokens = await request<{ accessToken: string; refreshToken: string }>('/admin/auth/login', jsonBody({ username, password }), false);
    setTokens(tokens.accessToken, tokens.refreshToken);
  },
  osReleases: () => request<OsReleaseRow[]>('/admin/os-releases'),
  createOsRelease: (row: OsReleaseRow) => request<OsReleaseRow>('/admin/os-releases', jsonBody(row)),
  updateOsRelease: (id: string, row: OsReleaseRow) => request<OsReleaseRow>(`/admin/os-releases/${id}`, { method: 'PUT', body: JSON.stringify(row) }),
  deleteOsRelease: (id: string) => request<{ ok: boolean }>(`/admin/os-releases/${id}`, { method: 'DELETE' }),

  softwareVersions: () => request<SoftwareVersionRow[]>('/admin/software-versions'),
  createSoftwareVersion: (row: SoftwareVersionRow) => request<SoftwareVersionRow>('/admin/software-versions', jsonBody(row)),
  updateSoftwareVersion: (id: string, row: SoftwareVersionRow) => request<SoftwareVersionRow>(`/admin/software-versions/${id}`, { method: 'PUT', body: JSON.stringify(row) }),
  deleteSoftwareVersion: (id: string) => request<{ ok: boolean }>(`/admin/software-versions/${id}`, { method: 'DELETE' }),

  packs: () => request<Array<{ id: string; code: string; name: string; description?: string; enabled: boolean }>>('/admin/packs'),
  togglePack: (id: string, enabled: boolean) => request<{ ok: boolean }>(`/admin/packs/${id}/enabled?enabled=${enabled}`, { method: 'PUT' }),
  scripts: (packCode: string) => request<ScriptRow[]>(`/admin/scripts?packCode=${encodeURIComponent(packCode)}`),
  createScript: (row: ScriptRow & { packCode: string; published: boolean }) => request<{ id: string }>('/admin/scripts', jsonBody(row)),

  resolveTest: (data: { osFamily: string; osVersion: string; arch: string; packCode: string }) =>
    request<unknown>('/admin/resolve/test', jsonBody(data)),
  auditLogs: () => request<AuditRow[]>('/admin/audit-logs?size=100')
};
