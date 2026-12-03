import type {
  ApiErrorBody,
  AppSettings,
  CreateJobRequest,
  CreateServerRequest,
  CurrentUser,
  JobInfo,
  LogEvent,
  PackDetail,
  PackSummary,
  ServerInfo,
  SetupStatus,
  SystemInfo,
  TestServerResult
} from '@knoshop/contracts';

export class RequestError extends Error {
  constructor(
    public readonly code: string,
    message: string,
    public readonly status: number,
    public readonly details?: Record<string, unknown>
  ) {
    super(message);
  }
}

function cookie(name: string): string | undefined {
  const found = document.cookie.split('; ').find((item) => item.startsWith(`${name}=`));
  return found?.slice(name.length + 1);
}

export function currentServerId(): string {
  return localStorage.getItem('knoshop:server') ?? 'local';
}

export function setCurrentServerId(id: string): void {
  localStorage.setItem('knoshop:server', id);
  window.dispatchEvent(new CustomEvent('knoshop:server-changed', { detail: id }));
}

async function request<T>(path: string, init: RequestInit = {}): Promise<T> {
  const response = await fetch(`/api${path}`, {
    credentials: 'same-origin',
    ...init,
    headers: {
      'Content-Type': 'application/json',
      'X-CSRF-Token': cookie('knoshop_csrf') ?? '',
      'X-Knoshop-Server': currentServerId(),
      ...init.headers
    }
  });
  if (!response.ok) {
    const body = (await response.json().catch(() => ({}))) as ApiErrorBody;
    if (response.status === 401 && !path.startsWith('/auth/')) {
      window.location.href = '/login';
    }
    throw new RequestError(body.code ?? 'KSH-5000', body.message ?? `HTTP ${response.status}`, response.status, body.details);
  }
  if (response.status === 204) return undefined as T;
  return response.json() as Promise<T>;
}

function body(data: unknown): RequestInit {
  return { body: JSON.stringify(data) };
}

export const api = {
  setupStatus: () => request<SetupStatus>('/setup/status'),
  init: (data: { username: string; password: string; token?: string }) =>
    request<CurrentUser>('/setup/init', { method: 'POST', ...body(data) }),
  login: (data: { username: string; password: string }) =>
    request<CurrentUser>('/auth/login', { method: 'POST', ...body(data) }),
  logout: () => request<{ ok: boolean }>('/auth/logout', { method: 'POST' }),
  me: () => request<CurrentUser>('/auth/me'),
  changePassword: (currentPassword: string, newPassword: string) =>
    request<{ ok: boolean }>('/auth/password', { method: 'POST', ...body({ currentPassword, newPassword }) }),

  servers: () => request<ServerInfo[]>('/servers'),
  createServer: (data: CreateServerRequest) => request<ServerInfo>('/servers', { method: 'POST', ...body(data) }),
  updateServer: (id: string, data: Partial<CreateServerRequest>) =>
    request<ServerInfo>(`/servers/${id}`, { method: 'PATCH', ...body(data) }),
  deleteServer: (id: string) => request<{ ok: boolean }>(`/servers/${id}`, { method: 'DELETE' }),
  testServer: (id: string) => request<TestServerResult>(`/servers/${id}/test`, { method: 'POST' }),

  packs: (serverId = currentServerId()) => request<PackSummary[]>(`/packs?serverId=${encodeURIComponent(serverId)}`),
  pack: (code: string, serverId = currentServerId()) =>
    request<PackDetail>(`/packs/${encodeURIComponent(code)}?serverId=${encodeURIComponent(serverId)}`),

  jobs: () => request<JobInfo[]>('/jobs'),
  job: (id: string) => request<JobInfo>(`/jobs/${id}`),
  logs: (id: string, after = 0) => request<LogEvent[]>(`/jobs/${id}/logs?after=${after}`),
  createJob: (data: CreateJobRequest) => request<JobInfo>('/jobs', { method: 'POST', ...body(data) }),
  cancelJob: (id: string) => request<JobInfo>(`/jobs/${id}/cancel`, { method: 'POST' }),

  systemInfo: () => request<SystemInfo>('/system/info'),
  settings: () => request<AppSettings>('/settings'),
  updateSettings: (data: Record<string, unknown>) =>
    request<{ ok: boolean; restartRequired: boolean }>('/settings', { method: 'PATCH', ...body(data) })
};

export function streamJobLogs(jobId: string, onLog: (line: LogEvent) => void, onState: (state: { status: string }) => void): EventSource {
  const source = new EventSource(`/api/jobs/${jobId}/stream`);
  source.addEventListener('log', (event) => {
    try { onLog(JSON.parse((event as MessageEvent<string>).data) as LogEvent); } catch { /* ignore malformed */ }
  });
  source.addEventListener('state', (event) => {
    try { onState(JSON.parse((event as MessageEvent<string>).data) as { status: string }); } catch { /* ignore malformed */ }
  });
  return source;
}
