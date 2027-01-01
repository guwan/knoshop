/** 四侧共享的 DTO、枚举与错误码。禁止在此引入任何运行时依赖。 */

export const KSHOP_ERROR_CODES = {
  UNAUTHORIZED: 'KSH-4010',
  FORBIDDEN: 'KSH-4030',
  NOT_FOUND: 'KSH-4040',
  CONFLICT: 'KSH-4090',
  VALIDATION: 'KSH-4220',
  RATE_LIMITED: 'KSH-4290',
  TARGET_UNREACHABLE: 'KSH-3201',
  HOST_KEY_CHANGED: 'KSH-3202',
  UNSUPPORTED_OS: 'KSH-4404',
  SCRIPT_CHECKSUM: 'KSH-4512',
  JOB_LOCKED: 'KSH-5201',
  CATALOG_UNAVAILABLE: 'KSH-5301'
} as const;

export type KshopErrorCode = (typeof KSHOP_ERROR_CODES)[keyof typeof KSHOP_ERROR_CODES];

export interface ApiErrorBody {
  code: KshopErrorCode | string;
  message: string;
  details?: Record<string, unknown>;
  traceId?: string;
}

export type OsFamily = 'ubuntu' | 'debian' | 'rhel' | 'centos' | 'alpine';
export type Arch = 'x86_64' | 'arm64' | 'any';
export type InstallMethod = 'apt' | 'yum' | 'apk' | 'tarball' | 'binary' | 'bundled';
export type MatchMode = 'exact' | 'fallback-version' | 'fallback-arch' | 'unsupported';

export interface OsFingerprint {
  family: string;
  version: string;
  arch: string;
}

export interface ResolvedItem {
  key: string;
  version: string;
  method: InstallMethod;
  source: string;
  package?: string;
  vendor?: string;
  alternatives: string[];
  notes?: string;
}

export interface ResolvedScript {
  repo: string;
  ref: string;
  path: string;
  sha256: string;
}

export interface ResolveRequest {
  osFamily: string;
  osVersion: string;
  arch: string;
  packCode: string;
  overrides?: Record<string, string>;
}

export interface ResolveResponse {
  traceId: string;
  os: OsFingerprint & { matched: MatchMode; fromVersion?: string };
  pack: { code: string; name: string; description?: string };
  items: ResolvedItem[];
  script: ResolvedScript;
  cached?: boolean;
}

export type JobStatus = 'queued' | 'running' | 'succeeded' | 'failed' | 'cancelled';
export type StepStatus = 'pending' | 'running' | 'succeeded' | 'skipped' | 'failed';

export interface JobStep {
  id: string;
  jobId: string;
  seq: number;
  key: string;
  label: string;
  status: StepStatus;
  startedAt?: string;
  finishedAt?: string;
}

export interface JobInfo {
  id: string;
  serverId: string;
  packCode: string;
  status: JobStatus;
  params: Record<string, unknown>;
  exitCode?: number;
  error?: string;
  createdBy: string;
  createdAt: string;
  startedAt?: string;
  finishedAt?: string;
  steps: JobStep[];
}

export interface CreateJobRequest {
  serverId: string;
  packCode: string;
  overrides?: Record<string, string>;
  /** 幂等键：相同 key 的重复提交直接返回已有作业 */
  idempotencyKey?: string;
}

export interface BackupInfo {
  path: string;
  sizeBytes: number;
  sha256: string;
  createdAt: string;
  integrityCheck: string;
}

export interface LogEvent {
  seq: number;
  stream: 'stdout' | 'stderr';
  line: string;
  ts: string;
  level?: 'info' | 'warn' | 'error';
}

export interface StateEvent {
  status: JobStatus;
  step?: string;
  label?: string;
}

export interface ProgressEvent {
  percent: number;
  current?: number;
  total?: number;
  label: string;
}

export interface InstallEvent {
  package: string;
  manager: string;
  version?: string;
  status: string;
  detail?: string;
}

export interface ConfigureEvent {
  component: string;
  target: string;
  path: string;
  status: string;
  checksum?: string;
  detail?: string;
}

export type ServerKind = 'local' | 'ssh';
export type AuthType = 'none' | 'password' | 'privateKey';

export interface ServerInfo {
  id: string;
  name: string;
  kind: ServerKind;
  host: string;
  port: number;
  username: string;
  authType: AuthType;
  sudoMode: 'none' | 'nopasswd' | 'password';
  hostKeyFp?: string;
  status: 'unknown' | 'online' | 'offline';
  lastCheckedAt?: string;
  fingerprint?: OsFingerprint;
  tags: string[];
  createdAt: string;
}

export interface CreateServerRequest {
  name: string;
  kind: ServerKind;
  host?: string;
  port?: number;
  username?: string;
  authType?: AuthType;
  secret?: string;
  sudoMode?: ServerInfo['sudoMode'];
  hostKeyFp?: string;
  tags?: string[];
}

export interface TestServerResult {
  ok: boolean;
  latencyMs: number;
  fingerprint?: OsFingerprint;
  hostKeyFp?: string;
  sudoAvailable: boolean;
  error?: string;
}

export interface PackSummary {
  code: string;
  name: string;
  description?: string;
  items: ResolvedItem[];
  unresolved?: boolean;
  /** 用户自定义包（可编辑/删除）；内置包仅可复制 */
  custom?: boolean;
  customId?: string;
}

export interface CustomPackInfo {
  id: string;
  code: string;
  name: string;
  description?: string;
  yaml: string;
  createdAt: string;
  updatedAt: string;
}

export interface SaveCustomPackRequest {
  code: string;
  yaml: string;
}

export interface PackDetail extends PackSummary {
  script: ResolvedScript;
  os: ResolveResponse['os'];
}

export interface SetupStatus {
  initialized: boolean;
}

export interface InitRequest {
  username: string;
  password: string;
  token?: string;
}

export interface LoginRequest {
  username: string;
  password: string;
  remember?: boolean;
}

export interface CurrentUser {
  id: string;
  username: string;
  role: string;
  createdAt: string;
}

export interface SystemInfo extends OsFingerprint {
  hostname: string;
  knoshopVersion: string;
  port: number;
  uptimeSeconds: number;
}

export type NotifyWebhookKind =
  | 'raw' | 'wecom' | 'dingtalk' | 'feishu'
  | 'slack' | 'discord' | 'telegram' | 'ntfy' | 'pushover';

/** 通知配置视图：密钥只回传是否已配置，绝不回显明文。 */
export interface NotifySettingsView {
  webhookUrl: string;
  webhookKind: NotifyWebhookKind;
  jobEvents: boolean;
  alertEvents: boolean;
  email: {
    smtpHost: string;
    smtpPort: number;
    smtpUser: string;
    smtpPasswordConfigured: boolean;
    smtpSecurity: 'none' | 'starttls' | 'tls' | '';
    from: string;
    to: string;
  };
  dingtalk: { webhookUrl: string; secretConfigured: boolean };
  sms: {
    provider: 'twilio' | 'webhook' | '';
    webhookUrl: string;
    accountSid: string;
    authTokenConfigured: boolean;
    apiKeyConfigured: boolean;
    from: string;
    to: string;
  };
}

export interface MonitorRules {
  enabled: boolean;
  intervalSeconds: number;
  serverDown: boolean;
  sslExpiryDays: number;
  cpuPercent: number;
  memPercent: number;
  diskPercent: number;
  cooldownSeconds: number;
}

export interface AlertEvent {
  key: string;
  kind: string;
  serverId: string;
  title: string;
  message: string;
  severity: 'critical' | 'warning' | 'info' | string;
  status: 'firing' | 'resolved';
  firstSeenAt: string;
  lastSeenAt: string;
  lastNotifiedAt: string;
  resolvedAt: string;
}

export interface AlertHistory {
  id: string;
  alertKey: string;
  kind: string;
  serverId: string;
  title: string;
  message: string;
  severity: string;
  status: 'firing' | 'resolved';
  createdAt: string;
}

export interface MonitorSummary {
  serversChecked: number;
  serversOnline: number;
  certsChecked: number;
  resourceChecks: number;
  alertsFiring: number;
  alertsStarted: number;
  alertsResolved: number;
}

export interface AppSettings {
  server: { host: string; port: number; publicUrl: string };
  catalog: { baseUrl: string; timeoutMs: number; cacheTtlSeconds: number; offlineFallback: boolean };
  scripts: { baseUrl: string; ref: string; verifySha256: boolean };
  security: { sessionTtlHours: number; loginRateLimit: string; allowRemoteWithoutTls: boolean };
  notify: NotifySettingsView;
  monitor: MonitorRules;
  mirrors?: { gradle: MirrorChoice; javaRepo: MirrorChoice; npmRegistry: MirrorChoice };
}

// ---------- 应用部署（backend = Java，kotlin = Kotlin/JVM，frontend = Node 静态站点） ----------

export type DeployProjectType = 'backend' | 'kotlin' | 'go' | 'python' | 'node-service' | 'frontend';
export type DeployAction = 'deploy' | 'start' | 'stop' | 'restart' | 'nginx' | 'status';
export type MirrorChoice = 'official' | 'tencent' | 'aliyun' | 'npmmirror';

export interface DeployAppInfo {
  id: string;
  name: string;
  projectType: DeployProjectType;
  serverId: string;
  gitRepo: string;
  gitBranch: string;
  /** 代码存放父目录（代码目录 = codePath/name） */
  codePath: string;
  appHome: string;
  logPath?: string;
  javaHome?: string;
  springProfile?: string;
  jvmXms?: string;
  jvmXmx?: string;
  jvmExtraOpts?: string;
  appConfigFile?: string;
  /** JDK 特性版本（如 21/26）；留空用目标机 java，缺失自动安装 Temurin */
  jdkVersion?: string;
  /** Gradle 发行版镜像：official | tencent */
  gradleMirror?: MirrorChoice;
  /** Java 依赖仓库镜像：official | tencent | aliyun */
  javaRepoMirror?: MirrorChoice;
  nodeHome?: string;
  pkgManager?: string;
  distDir?: string;
  /** Node 版本；留空用目标机 node，缺失自动安装（PATH 前置引用） */
  nodeVersion?: string;
  /** pnpm/yarn 版本；留空用目标机已有或最新 */
  pkgVersion?: string;
  /** npm registry 镜像：official | npmmirror | tencent */
  npmRegistryMirror?: MirrorChoice;
  /** nginx server_name（域名/IP）；留空 catch-all */
  domain?: string;
  /** 后端监听端口（nginx 反代目标）；0 = 未配置 */
  appPort?: number;
  createdAt: string;
  updatedAt: string;
}

export interface CreateDeployAppRequest {
  name: string;
  projectType: DeployProjectType;
  serverId: string;
  gitRepo: string;
  gitBranch?: string;
  codePath?: string;
  appHome?: string;
  logPath?: string;
  javaHome?: string;
  springProfile?: string;
  jvmXms?: string;
  jvmXmx?: string;
  jvmExtraOpts?: string;
  appConfigFile?: string;
  jdkVersion?: string;
  gradleMirror?: MirrorChoice;
  javaRepoMirror?: MirrorChoice;
  nodeHome?: string;
  pkgManager?: string;
  distDir?: string;
  nodeVersion?: string;
  pkgVersion?: string;
  domain?: string;
  appPort?: number;
}

export interface DeployActionRequest {
  action: DeployAction;
}

export interface DeployAppStatus {
  running: boolean;
  pid?: number;
}

// ---------- 统一管理组件（运行时 / 系统服务 / Shell / 系统概况） ----------

export type ComponentCategory = 'runtime' | 'service' | 'shell';
export type ComponentAction =
  | 'probe'
  | 'install'
  | 'uninstall'
  | 'switch-version'
  | 'start'
  | 'stop'
  | 'restart'
  | 'enable'
  | 'disable'
  | 'allow-port'
  | 'deny-ip'
  | 'ban-ip'
  | 'unban-ip'
  | 'set-option'
  | 'select';

export interface ConfigOption {
  value: string;
  label: string;
}

/** UI 据此自动生成配置表单（schema 驱动，避免每种服务写一套页面） */
export interface ComponentConfigField {
  key: string;
  label: string;
  type: 'text' | 'number' | 'boolean' | 'select';
  required?: boolean;
  options?: ConfigOption[];
  placeholder?: string;
  help?: string;
  default?: string;
}

export interface ComponentState {
  installed: boolean;
  version?: string;
  path?: string;
  running?: boolean;
  detail?: string;
  checkedAt?: string;
  error?: string;
}

export interface ManagedComponent {
  key: string;
  category: ComponentCategory;
  name: string;
  description: string;
  capabilities: ComponentAction[];
  configSchema: ComponentConfigField[];
  config: Record<string, string>;
  state?: ComponentState;
}

export interface ComponentActionRequest {
  action: ComponentAction;
  params?: Record<string, string>;
}

/** 组件更新检查结果：node/jdk 对比官方发行版；包管理器组件仅提示升级方式。 */
export interface ComponentUpdateCheck {
  key: string;
  installedVersion?: string;
  latestVersion?: string;
  /** undefined 表示无法比较（系统包管理器组件 / 未探测）。 */
  upToDate?: boolean;
  source: string;
  note?: string;
}

export interface SaveComponentConfigRequest {
  config: Record<string, string>;
}

/** 资源趋势采样点（dashboard 曲线）。 */
export interface OverviewTrendPoint {
  ts: string;
  load1?: number;
  memUsedMb?: number;
  memTotalMb?: number;
  diskUsedGb?: number;
  diskTotalGb?: number;
}

export interface ServerOverview {
  serverId: string;
  hostname: string;
  os: OsFingerprint;
  knoshopVersion?: string;
  cpuUsagePercent?: number;
  load1?: number;
  memTotalMb?: number;
  memUsedMb?: number;
  diskTotalGb?: number;
  diskUsedGb?: number;
  uptimeSeconds?: number;
  shell?: string;
  componentCount: number;
  installedCount: number;
  runningJobCount: number;
  failedJobCount: number;
  checkedAt?: string;
  stale?: boolean;
}
