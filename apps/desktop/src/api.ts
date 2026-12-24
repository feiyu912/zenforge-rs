export type ThemeId = 'warm-cream' | 'obsidian' | 'midnight' | 'pure-light';

export interface RunSummary {
  run_id: string;
  title: string;
  status: string;
  seq: number;
  turn_count: number;
  workspace: string | null;
  workspace_name: string | null;
  updated_at?: string | null;
}

export interface HistoryMessage {
  role: string;
  content: string;
}

export interface HistoryToolStep {
  id: string;
  name: string;
  args: unknown;
  output?: string | null;
  is_error: boolean;
  preamble?: string | null;
}

export interface ImageInput {
  artifact_id?: string;
  data_base64?: string;
  media_type?: string;
  filename?: string;
}

export interface TurnImageMeta {
  artifact_id?: string;
  url?: string;
  media_type?: string;
  filename?: string;
}

export interface HistoryTurn {
  user: string;
  thinking?: string | null;
  steps: HistoryToolStep[];
  images?: TurnImageMeta[];
  answer: string;
}

export interface HistoryUsage {
  input_tokens: number;
  output_tokens: number;
  total_tokens: number;
  cached_tokens?: number;
}

export interface ContextBreakdown {
  limit_tokens: number;
  system_prompt_tokens: number;
  system_tools_tokens: number;
  skills_tokens: number;
  skills_count: number;
  messages_tokens: number;
  used_tokens: number;
  percent: number;
}

export interface CompactResponse {
  ok: boolean;
  compacted: boolean;
  message?: string;
  before_tokens: number;
  after_tokens: number;
  saved_tokens: number;
  summary_preview?: string;
  context?: ContextBreakdown;
}

export interface HistoryEvent {
  seq: number;
  type?: string;
  event?: { type: string; [k: string]: unknown };
  title?: string;
  status?: string;
  last_seq?: number;
  turn_count?: number;
  workspace?: string | null;
  workspace_name?: string | null;
  messages?: HistoryMessage[];
  turns?: HistoryTurn[];
  usage?: HistoryUsage;
  context?: ContextBreakdown;
  /** Error of the latest `RunFailed` event in `events.jsonl`, cleared by completion. */
  error?: string | null;
}

/** One persistent child subagent linked to a parent conversation run. */
export interface SubagentRunSummary {
  run_id: string;
  role: string;
  kind: string;
  title: string;
  status: string;
  turn_count: number;
  updated_at?: string | null;
}

export interface ApprovalItem {
  id: string;
  run_id: string;
  kind:
    | { type: 'shell_command'; command: string }
    | { type: 'tool_call'; name: string; args: unknown }
    | { type: 'sandbox_escalation'; command: string; backend: string; denial: string };
  reason: string;
  created_at: string;
}

export interface BotInfo {
  id: string;
  name: string;
  description: string;
  instructions: string;
  memory_namespace: string;
  workspace?: string | null;
  schedule_spec?: string | null;
  timezone: string;
  max_tokens?: number | null;
  max_tool_calls?: number | null;
  max_wall_time_secs?: number | null;
  allow_overlap: boolean;
  enabled: boolean;
  /** Condition watchers that trigger the bot when their observed state changes. */
  watchers?: BotWatcher[];
  last_scheduled_at?: string | null;
  /** URL-style handle auto-slugged from `name` when empty. */
  handle: string;
  /** Emoji or short glyph shown beside the bot's name. */
  avatar: string;
  /** The bot's dedicated persistent conversation thread. */
  thread_run_id?: string | null;
  model_override?: string | null;
  reasoning_effort?: string | null;
  enabled_tools: string[];
  enabled_skills: string[];
  allow_computer_use: boolean;
  notify_on_complete: boolean;
  notify_on_approval: boolean;
  unread_count: number;
  /** Computed by the server: `working`, `waiting_approval`, `paused` or `idle`. */
  live_status?: 'working' | 'waiting_approval' | 'paused' | 'idle' | string;
  created_at: string;
  updated_at: string;
  activity?: BotActivity[];
  memories?: BotMemory[];
}

/** One proactive inbox entry: a bot report, error, approval prompt or alert. */
/** One condition watcher attached to a bot (`git`, `path` or `web`). */
export interface BotWatcher {
  id?: string;
  kind: 'git' | 'path' | 'web';
  target: string;
  interval_secs?: number;
  enabled?: boolean;
}

/** Result of `POST /bots/{id}/watchers/check`. */
export interface WatcherCheckReport {
  checked: number;
  triggered: boolean;
  changes: string[];
}

/** The bot-shaped routine draft distilled from a run by `POST /runs/{id}/save-as-bot`. */
export interface BotRoutineDraft {
  name: string;
  handle: string;
  avatar: string;
  description: string;
  instructions: string;
  workspace?: string | null;
  allow_computer_use: boolean;
  schedule_spec?: string | null;
}

export type SaveAsBotResponse =
  | { created: false; draft: BotRoutineDraft }
  | { created: true; bot: BotInfo };

/** One proactive inbox entry: a bot report, error, approval prompt or alert. */
export interface BotInboxItem {
  id: string;
  bot_id: string;
  bot_name: string;
  bot_avatar: string;
  bot_handle: string;
  run_id?: string | null;
  /** `report`, `error`, `approval` or `alert`. */
  kind: string;
  title: string;
  summary: string;
  read: boolean;
  created_at: string;
}

export interface BotInboxResponse {
  items: BotInboxItem[];
  unread_count: number;
}

/** One curated starter template served by `GET /bots/templates`. */
export interface BotTemplate {
  id: string;
  name: string;
  handle: string;
  avatar: string;
  description: string;
  instructions: string;
  schedule_spec?: string | null;
  allow_computer_use: boolean;
  notify_on_complete: boolean;
  notify_on_approval: boolean;
}

/** The draft produced by `POST /bots/parse-natural` (also the shape of a save-as-bot routine draft). */
export interface ParsedBotDraft {
  name: string;
  handle: string;
  avatar: string;
  description: string;
  instructions: string;
  workspace?: string | null;
  schedule_spec?: string | null;
  allow_computer_use: boolean;
}

export interface BotThreadResponse {
  bot_id: string;
  thread_run_id?: string | null;
  live_status: 'working' | 'waiting_approval' | 'paused' | 'idle' | string;
  history?: HistoryEvent | null;
  pending_approvals: ApprovalItem[];
}

export interface BotActivity {
  id: string;
  bot_id: string;
  run_id?: string | null;
  trigger: string;
  status: string;
  started_at: string;
  finished_at?: string | null;
  summary?: string | null;
  error?: string | null;
}

export interface BotMemory {
  id: string;
  text: string;
  tags: string[];
  project: string;
  scope: string;
}

export interface TeamInfo {
  team_id: string;
  created_at: string;
  status: string;
  total_tokens: number;
  results: Array<{
    task_id: string;
    role: string;
    status: string;
    summary: string;
    error: string | null;
    tokens_used: number;
    duration_ms: number;
  }>;
  /** Board entries may arrive in spec (`sender`/`topic`/`content`) or Rust-native (`from`/`kind`/`body`) form. */
  board_messages: Array<{ sender: string; topic: string; content: string; ts?: string }>;
  error: string | null;
  /** Hardware optimization profile chosen for the swarm, e.g. `apple_unified_metal`. */
  topology?: string;
  optimization_profile?: string;
  infra_concurrency_cap?: number;
  scheduling_notes?: string[];
  total_input_tokens?: number;
  total_cached_tokens?: number;
  cache_hit_rate?: number;
}

export interface ArtifactInfo {
  id: string;
  sha256: string;
  mime_type: string;
  filename: string;
  size_bytes: number;
  run_id: string | null;
  created_at: string;
}

export interface ComputerStatus {
  enabled: boolean;
  killed: boolean;
  browser_enabled: boolean;
  platform: string;
}

export type ComputerMode = 'auto' | 'traditional' | 'local_vla' | 'remote_vla';

export interface ComputerCapabilities {
  platform: string;
  permissions: { screen_recording: boolean; accessibility: boolean; probed: boolean };
  mode: ComputerMode;
  effective_mode: ComputerMode;
  lease_holder: string | null;
  killed: boolean;
  enabled: boolean;
  remote_screenshot_consent: boolean;
  vla_endpoint: string | null;
  vla_health: { ok: boolean; rtt_ms: number; model_version: string } | null;
  max_vla_rtt_ms: number;
  dry_run: boolean;
}

export interface ComputerConfig {
  mode: ComputerMode;
  vla_endpoint: string;
  remote_screenshot_consent: boolean;
  max_vla_rtt_ms: number;
  dry_run: boolean;
  vlm_thinking?: boolean;
}

/** Rolling metrics of one `ComputerUseSession` run (`SessionMetrics`). */
export interface ComputerSessionMetrics {
  frames_captured: number;
  frames_changed: number;
  stale_frames_dropped: number;
  perception_calls: number;
  policy_calls: number;
  actions_executed: number;
  vla_delegations: number;
  avg_perception_ms: number;
  avg_policy_ms: number;
  elapsed_ms?: number;
}

export type ComputerSessionState = 'idle' | 'running' | 'completed' | 'stopped' | 'failed';

/** Point-in-time snapshot of a session (`SessionSnapshot`). */
export interface ComputerSessionSnapshot {
  session_id: string;
  state: ComputerSessionState;
  goal: string;
  last_steer?: string | null;
  detail?: string | null;
  metrics: ComputerSessionMetrics;
}

/** `GET /computer/session`: whether a session is live plus the latest snapshot. */
export interface ComputerSessionStatus {
  active: boolean;
  session: ComputerSessionSnapshot | null;
}

export interface ComputerSessionSteerResponse {
  ok: boolean;
  steered: boolean;
  error?: string;
}

export interface ComputerSessionStartResponse {
  ok: boolean;
  session_id: string;
  goal: string;
}

export interface ComputerSessionStopResponse {
  ok: boolean;
  stopped: boolean;
}

export type ComputeBackend = 'metal' | 'cuda' | 'cpu' | 'cloud_api' | 'remote_node';

export interface AcceleratorInfo {
  backend: ComputeBackend;
  name: string;
  vram_total_mb: number;
  vram_budget_mb: number;
  unified_memory: boolean;
}

export interface HardwareProfile {
  os: string;
  arch: string;
  cpu_brand: string;
  cpu_cores: number;
  ram_total_mb: number;
  accelerators: AcceleratorInfo[];
  primary_local_backend: ComputeBackend;
  probed_at: string;
}

export type ModelCapability = 'text' | 'vision' | 'gui_vla' | 'tool_use' | 'reasoning';

export interface ModelDescriptor {
  id: string;
  name: string;
  backend: ComputeBackend;
  capabilities: ModelCapability[];
  memory_mb: number;
  context_window: number;
  endpoint?: string | null;
  model_ref: string;
  worker_id?: string | null;
  enabled: boolean;
  builtin?: boolean;
}

export type WorkerState = 'stopped' | 'starting' | 'ready' | 'unhealthy' | 'stopping' | 'error';

export interface WorkerSnapshot {
  id: string;
  name: string;
  kind: string;
  backend: ComputeBackend;
  model_ref: string;
  endpoint: string;
  memory_mb: number;
  state: WorkerState;
  pid?: number | null;
  started_at?: string | null;
  last_health_at?: string | null;
  last_error?: string | null;
  active_sessions: number;
  recent_logs: string[];
}

export interface WorkerStartOverrides {
  model_ref?: string | null;
  backend?: string | null;
  port?: number | null;
  vllm_url?: string | null;
  health_timeout_ms?: number | null;
}

export type TaskPriority = 'computer_use_realtime' | 'interactive' | 'subagent' | 'background_bot';

export interface CapabilityRequest {
  capability: ModelCapability;
  priority: TaskPriority;
  prefer_local?: boolean;
  latency_sensitive?: boolean;
  min_context_window?: number | null;
}

export interface RoutingDecision {
  model_id: string;
  model_name: string;
  backend: ComputeBackend;
  endpoint?: string | null;
  worker_id?: string | null;
  fallback_used: boolean;
  reason: string;
}

export interface InfraStatus {
  hardware: HardwareProfile;
  models: ModelDescriptor[];
  workers: WorkerSnapshot[];
  allocated_memory_mb: number;
  vram_budget_mb: number;
  recommended_swarm_concurrency: number;
}

export type ComputerConfigUpdate = Partial<ComputerConfig>;

export interface ModelProfile {
  id: string;
  name?: string;
  provider: string;
  base_url: string;
  model: string;
  api_key_set?: boolean;
  active?: boolean;
  context_window?: number;
}

export interface ModelConfigDocument {
  provider: string;
  base_url: string;
  model: string;
  api_key_set: boolean;
  active_profile: string;
  reasoning_effort: string;
  supported_efforts: string[];
  profiles: ModelProfile[];
  context_window?: number;
}

export type ModelConfig = ModelConfigDocument;

export interface ModelProfileInput {
  id: string;
  name?: string;
  provider: string;
  base_url: string;
  model: string;
  api_key?: string;
  context_window?: number;
}

export interface ModelConfigUpdate {
  profiles?: ModelProfileInput[];
  active_profile?: string;
  reasoning_effort?: string;
  context_window?: number;
}

export interface ModelProbeRequest {
  profile_id?: string;
  provider?: string;
  base_url?: string;
  model?: string;
  api_key?: string;
}

export interface ModelProbeResponse {
  ok: boolean;
  reply?: string;
  error?: string;
}

export function modelProfileLabel(profile?: Partial<ModelProfile> | null): string {
  if (!profile) return 'default';
  return profile.model || profile.name || profile.id || 'default';
}

export function effortLabel(value: string): string {
  const labels: Record<string, string> = {
    'off': 'Off',
    'auto': 'Auto',
    'low': 'Low',
    'medium': 'Medium',
    'high': 'High',
    'xhigh': 'Extra High',
    'max': 'Max',
  };
  return labels[value.toLowerCase()] ?? value;
}

export interface WebConfig {
  searxng_url?: string;
  jina_fallback?: boolean;
  rrf_merge?: boolean;
  exa_api_key?: string;
  tavily_api_key?: string;
  brave_api_key?: string;
  firecrawl_url?: string;
  exa_api_key_set?: boolean;
  tavily_api_key_set?: boolean;
  brave_api_key_set?: boolean;
}

/** Key-free view served by `GET /config/web`. */
export interface WebSearchConfig {
  searxng_url: string;
  has_deepseek_key: boolean;
  has_tavily_key: boolean;
  has_brave_key: boolean;
  has_exa_key: boolean;
  active_providers: string[];
}

/** Partial update sent to `POST /config/web`; omitted fields keep their value. */
export interface WebSearchConfigUpdate {
  searxng_url?: string;
  deepseek_api_key?: string;
  tavily_api_key?: string;
  brave_api_key?: string;
  exa_api_key?: string;
}

export interface WebTestSearchResult {
  title: string;
  url: string;
  snippet: string;
}

export interface WebTestResponse {
  ok: boolean;
  elapsed_ms: number;
  provider: string;
  count: number;
  results: WebTestSearchResult[];
  extractor: string;
  title: string;
  chars: number;
  preview_markdown: string;
  error?: string;
}

export interface WebTestRequest {
  kind: 'search' | 'fetch';
  query?: string;
  url?: string;
  searxng_url?: string;
  jina_fallback?: boolean;
  rrf_merge?: boolean;
  exa_api_key?: string;
  tavily_api_key?: string;
  brave_api_key?: string;
  firecrawl_url?: string;
}

export type MemoryPolicy = 'explicit_only' | 'auto' | 'off';

export interface MemoryEntry {
  id: string;
  text: string;
  tags: string[];
  project: string;
  scope: string;
  created_at?: string;
  updated_at?: string;
}

export interface MemoryProfileView {
  summary: string;
  char_count: number;
  max_chars: number;
  auto_analyze: boolean;
  analyzed_count: number;
  updated_at?: string | null;
  analyzing: boolean;
  last_error?: string | null;
}

export interface RuntimeConfig {
  workspace_root?: string;
  sandbox_mode?: string;
  approval_mode?: string;
  git_branch?: string | null;
  memory_policy?: MemoryPolicy;
  compaction_strategy?:
    | 'hybrid'
    | 'tool_output_prune'
    | 'recency_sliding'
    | 'full_overview_summary';
  auto_compaction_threshold?: number;
}

export interface WorkspaceBrowse {
  current: string;
  parent: string | null;
  recent: string[];
  dirs: Array<{ name: string; path: string }>;
}

export interface WorkspaceDiff {
  path: string;
  additions: number;
  deletions: number;
  diff: string;
}

export interface SkillInfo {
  name: string;
  description: string;
  path: string;
  source: string;
}

export interface SkillCandidate {
  slug: string;
  name: string;
  description: string;
  stage: string;
  qualification_notes?: string[];
  replay_count?: number;
}

export interface SkillCatalogItem {
  id: string;
  name: string;
  category: string;
  description: string;
  content: string;
  featured: boolean;
}

export interface McpServerInfo {
  id: string;
  name: string;
  command: string;
  args: string[];
  env?: Record<string, string>;
  enabled: boolean;
  created_at: string;
}

export interface McpPreset {
  name: string;
  command: string;
  args: string[];
  category: string;
  description: string;
  featured: boolean;
  /** Environment variables the server needs at launch (e.g. API keys). */
  env_vars?: string[];
  /** Official repository or documentation URL. */
  homepage?: string;
}

/** Env-var names a preset requires, including legacy string form; empty means zero-config. */
export function presetEnvRequirements(preset: Pick<McpPreset, 'env_vars'>): string[] {
  return (preset.env_vars ?? []).map((name) => name.trim()).filter(Boolean);
}

/** True when the preset can be installed with one click (no API key prompt). */
export function isZeroConfigPreset(preset: Pick<McpPreset, 'env_vars'>): boolean {
  return presetEnvRequirements(preset).length === 0;
}

export interface ImportMcpResponse {
  imported: McpServerInfo[];
  count: number;
}

export interface RegistryServerItem {
  name: string;
  title: string;
  description: string;
  version: string;
  repository_url?: string | null;
  registry_type: string;
  install_command?: string | null;
  install_args: string[];
  required_env: string[];
}

export interface RegistryResponse {
  servers: RegistryServerItem[];
  count?: number;
  offline?: boolean;
  error?: string;
}

export interface PairingInfo {
  device_id?: string;
  code?: string;
  token?: string;
  expires_at?: string;
  pair_path?: string;
  pair_url?: string;
  qr_svg?: string;
  lan_urls?: string[];
  lan_url?: string;
  [k: string]: unknown;
}

export interface PairingCompleteResponse {
  device?: { id: string; name: string; created_at: string };
  token: string;
}

export interface RelayConfig {
  enabled: boolean;
  relay_url: string;
  host_id: string;
  public_url: string | null;
  state: 'disabled' | 'connecting' | 'connected' | 'error';
  last_error?: string | null;
}

/** Error thrown by `request` that preserves the HTTP status (e.g. 401). */
export class ApiError extends Error {
  status: number;
  constructor(message: string, status: number) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
  }
}

export interface WorkItem {
  id: string;
  name: string;
  args: unknown;
  status: 'running' | 'done' | 'error';
  output?: string;
}

export interface LiveRunState {
  runId: string | null;
  thinking: string;
  isThinking: boolean;
  streamingText: string;
  isStreaming: boolean;
  inputTokens: number;
  outputTokens: number;
  totalTokens: number;
  workItems: WorkItem[];
  error: string | null;
  streamStartMs: number | null;
  outputChars: number;
  tokensPerSec: number | null;
  /** Provider-reported output tokens of the current generation burst. */
  stepOutputTokens: number;
  /** Characters emitted during the current generation burst (for speed). */
  stepChars: number;
}

const TOKEN_KEY = 'zf_device_token';
const IS_EMBEDDED_ORIGIN =
  typeof window !== 'undefined' &&
  (window.location.protocol === 'http:' || window.location.protocol === 'https:');
const API_BASE = IS_EMBEDDED_ORIGIN ? '' : 'http://127.0.0.1:8787';

const RELAY_PREFIX_RE = /^(\/r\/[^/]+)/;

/** Path prefix when served under Cloudflare Relay (`/r/<host_id>/...`), else empty. */
export function apiBasePrefix(): string {
  if (typeof window === 'undefined') return '';
  const pathName = window.location?.pathname ?? '';
  const match = pathName.match(RELAY_PREFIX_RE);
  return match ? match[1] : '';
}

/** Prefix a root-relative server path (e.g. `/artifacts/x`) with the relay base. */
export function withApiPrefix(path: string): string {
  const prefix = apiBasePrefix();
  if (!prefix || !path.startsWith('/')) return path;
  return `${prefix}${path}`;
}

export function getToken(): string {
  try {
    return localStorage.getItem(TOKEN_KEY) ?? '';
  } catch {
    return '';
  }
}

export function setToken(token: string) {
  if (token) localStorage.setItem(TOKEN_KEY, token);
  else localStorage.removeItem(TOKEN_KEY);
}

/**
 * Exchange a `?pair=<code>` link param for a device token so scanning a QR
 * code logs a phone in automatically. The param is always stripped; errors
 * resolve to `false` instead of throwing.
 */
export async function tryAutoPairFromUrl(): Promise<boolean> {
  if (typeof window === 'undefined') return false;
  let code: string | null = null;
  try {
    code = new URLSearchParams(window.location.search).get('pair');
  } catch {
    code = null;
  }
  if (!code) return false;

  const stripPairParam = () => {
    try {
      const url = new URL(window.location.href);
      url.searchParams.delete('pair');
      window.history.replaceState(null, '', `${url.pathname}${url.search}${url.hash}`);
    } catch {
      try {
        window.history.replaceState(null, '', window.location.pathname);
      } catch {
        /* ignore */
      }
    }
  };

  const clean = code.replace(/\D/g, '').slice(0, 6);
  if (clean.length !== 6) {
    stripPairParam();
    return false;
  }

  try {
    const res = await api.pairingComplete(clean, 'Mobile Browser');
    if (!res?.token) throw new Error('Pairing did not return a device token.');
    setToken(res.token);
    stripPairParam();
    return true;
  } catch {
    stripPairParam();
    return false;
  }
}

function authHeaders(extra: Record<string, string> = {}): Record<string, string> {
  const token = getToken();
  return token ? { ...extra, Authorization: `Bearer ${token}` } : extra;
}

async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  const res = await fetch(`${API_BASE}${apiBasePrefix()}${path}`, {
    method,
    headers: authHeaders(body === undefined ? {} : { 'Content-Type': 'application/json' }),
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await res.text();
  let data: unknown = null;
  try {
    data = text ? JSON.parse(text) : null;
  } catch {
    data = text;
  }
  if (!res.ok) {
    const msg =
      data && typeof data === 'object' && 'error' in data
        ? String((data as { error: unknown }).error)
        : `HTTP ${res.status}`;
    throw new ApiError(msg, res.status);
  }
  return data as T;
}

const get = <T>(path: string) => request<T>('GET', path);
const post = <T>(path: string, body: unknown = {}) => request<T>('POST', path, body);
const del = <T>(path: string) => request<T>('DELETE', path);

const PROVIDER_LABELS: Record<string, string> = {
  deepseek: 'DeepSeek Search',
  searxng: 'SearXNG',
  google_news_rss: 'Google News',
  google_news: 'Google News',
  bing_rss: 'Bing RSS',
  bing: 'Bing RSS',
  duckduckgo: 'DuckDuckGo',
  wikipedia: 'Wikipedia',
  exa: 'Exa',
  tavily: 'Tavily',
  brave: 'Brave',
};

function providerLabel(name: string): string {
  return PROVIDER_LABELS[name.trim().toLowerCase()] ?? name;
}

function deriveActiveProviders(raw: Record<string, unknown>): string[] {
  if (Array.isArray(raw.active_providers)) {
    return raw.active_providers.map((p) => providerLabel(String(p)));
  }
  const names: string[] = [];
  if (String(raw.searxng_url ?? '').trim()) names.push('searxng');
  if (raw.has_deepseek_key ?? raw.deepseek_api_key_set) names.push('deepseek');
  if (raw.has_exa_key ?? raw.exa_api_key_set) names.push('exa');
  if (raw.has_tavily_key ?? raw.tavily_api_key_set) names.push('tavily');
  if (raw.has_brave_key ?? raw.brave_api_key_set) names.push('brave');
  names.push('google_news_rss', 'bing_rss', 'duckduckgo', 'wikipedia');
  return names.map(providerLabel);
}

function normalizeWebSearchConfig(raw: unknown): WebSearchConfig {
  const cfg = (raw && typeof raw === 'object' ? raw : {}) as Record<string, unknown>;
  return {
    searxng_url: typeof cfg.searxng_url === 'string' ? cfg.searxng_url : '',
    has_deepseek_key: !!(cfg.has_deepseek_key ?? cfg.deepseek_api_key_set),
    has_tavily_key: !!(cfg.has_tavily_key ?? cfg.tavily_api_key_set),
    has_brave_key: !!(cfg.has_brave_key ?? cfg.brave_api_key_set),
    has_exa_key: !!(cfg.has_exa_key ?? cfg.exa_api_key_set),
    active_providers: deriveActiveProviders(cfg),
  };
}

export const api = {
  health: () => get<{ ok: boolean }>('/health'),
  runs: () => get<{ runs: RunSummary[] }>('/runs'),
  createRun: (prompt: string, images?: ImageInput[]) =>
    post<{ run_id: string; content?: string; job_id?: string }>(
      '/runs',
      images && images.length > 0 ? { prompt, images } : { prompt },
    ),
  runHistory: (id: string) => get<HistoryEvent>(`/runs/${encodeURIComponent(id)}/history`),
  runSubagents: (id: string) =>
    get<{ subagents: SubagentRunSummary[] }>(`/runs/${encodeURIComponent(id)}/subagents`),
  compactRun: (id: string) =>
    post<CompactResponse>(`/runs/${encodeURIComponent(id)}/compact`),
  steerRun: (id: string, prompt: string) =>
    post<{ ok: boolean; steered: boolean; run_id?: string }>(
      `/runs/${encodeURIComponent(id)}/steer`,
      { prompt },
    ),
  saveRunAsBot: (
    runId: string,
    body: { name?: string; schedule_spec?: string; create?: boolean } = { create: false },
  ) => post<SaveAsBotResponse>(`/runs/${encodeURIComponent(runId)}/save-as-bot`, body),
  continueRun: (id: string, prompt: string, images?: ImageInput[]) =>
    post<{ run_id: string; content?: string }>(
      `/runs/${encodeURIComponent(id)}/messages`,
      images && images.length > 0 ? { prompt, images } : { prompt },
    ),
  cancelRun: (id: string) => post<{ ok: boolean }>(`/runs/${encodeURIComponent(id)}/cancel`),
  deleteRun: (id: string) =>
    request<{ deleted: boolean; run_id: string; deleted_children?: number }>(
      'DELETE',
      `/runs/${encodeURIComponent(id)}`,
    ),
  approvals: () => get<{ approvals: ApprovalItem[] }>('/approvals'),
  resolveApproval: (id: string, decision: 'approved' | 'approved_for_session' | 'denied' = 'approved') =>
    post<{ ok: boolean }>(`/approvals/${encodeURIComponent(id)}`, { decision }),
  bots: () => get<{ bots: BotInfo[] }>('/bots'),
  bot: (id: string) => get<BotInfo>(`/bots/${encodeURIComponent(id)}`),
  createBot: (payload: Partial<BotInfo>) => post<BotInfo>('/bots', payload),
  updateBot: (id: string, payload: Partial<BotInfo>) =>
    post<BotInfo>(`/bots/${encodeURIComponent(id)}`, payload),
  deleteBot: (id: string) =>
    request<{ ok: boolean }>('DELETE', `/bots/${encodeURIComponent(id)}`),
  toggleBot: (id: string, enabled: boolean) =>
    post<BotInfo>(`/bots/${encodeURIComponent(id)}/toggle`, { enabled }),
  triggerBot: (id: string, prompt?: string) =>
    post<{ ok?: boolean; activity?: BotActivity; run_id?: string }>(
      `/bots/${encodeURIComponent(id)}/trigger`,
      prompt ? { prompt } : {},
    ),
  checkBotWatchers: (id: string) =>
    post<WatcherCheckReport>(`/bots/${encodeURIComponent(id)}/watchers/check`),
  botActivity: (id: string) =>
    get<{ activity: BotActivity[] }>(`/bots/${encodeURIComponent(id)}/activity`),
  botMemories: (namespace: string) =>
    get<{ memories: BotMemory[] }>(
      `/memories?scope=project&project=${encodeURIComponent(namespace)}`,
    ),
  botThread: (id: string) =>
    get<BotThreadResponse>(`/bots/${encodeURIComponent(id)}/thread`),
  sendBotMessage: (id: string, message: string, images?: ImageInput[]) =>
    post<{ accepted: boolean; run_id: string; activity_id: string }>(
      `/bots/${encodeURIComponent(id)}/message`,
      images && images.length > 0 ? { message, images } : { message },
    ),
  markBotRead: (id: string) =>
    post<{ ok: boolean }>(`/bots/${encodeURIComponent(id)}/read`),
  botsInbox: () => get<BotInboxResponse>('/bots/inbox'),
  markInboxRead: (itemId: string) =>
    post<{ ok: boolean }>(`/bots/inbox/${encodeURIComponent(itemId)}/read`),
  botTemplates: () => get<{ templates: BotTemplate[] }>('/bots/templates'),
  parseNaturalBot: (prompt: string) =>
    post<ParsedBotDraft>('/bots/parse-natural', { prompt }),
  memories: (scope = 'all', q = '') =>
    get<{ memories: MemoryEntry[] }>(
      `/memories?scope=${encodeURIComponent(scope)}&q=${encodeURIComponent(q)}`,
    ),
  createMemory: (payload: { text: string; scope?: string; project?: string; tags?: string[] }) =>
    post<{ memory?: MemoryEntry; id?: string }>('/memories', payload),
  deleteMemory: (id: string) =>
    request<{ deleted: boolean; id: string }>('DELETE', `/memories/${encodeURIComponent(id)}`),
  memoryProfile: () => get<MemoryProfileView>('/memories/profile'),
  updateMemoryProfile: (patch: { summary?: string; max_chars?: number; auto_analyze?: boolean }) =>
    post<MemoryProfileView>('/memories/profile', patch),
  analyzeMemoryProfile: (forceAll = false) =>
    post<MemoryProfileView>('/memories/profile/analyze', { force_all: forceAll }),
  clearMemoryProfile: () => del<MemoryProfileView>('/memories/profile'),
  teams: () => get<{ teams: TeamInfo[] }>('/teams'),
  runTeam: (payload: {
    team_id?: string;
    max_concurrency?: number;
    team_max_tokens?: number;
    topology?: 'task_board' | 'orchestrator_dag' | 'recursive_subagent';
    tasks: Array<{
      id: string;
      role: string;
      prompt: string;
      depends_on?: string[];
      write_isolated?: boolean;
    }>;
  }) => post<TeamInfo>('/teams/run', payload),
  artifacts: (runId?: string) =>
    get<{ artifacts: ArtifactInfo[] }>(runId ? `/artifacts?run_id=${encodeURIComponent(runId)}` : '/artifacts'),
  uploadArtifact: (body: {
    content_base64: string;
    content_type: string;
    filename?: string;
    run_id?: string;
  }) =>
    post<ArtifactInfo>('/artifacts', {
      content_base64: body.content_base64,
      mime_type: body.content_type,
      filename: body.filename ?? 'image',
      ...(body.run_id ? { run_id: body.run_id } : {}),
    }),
  computerStatus: () => get<ComputerStatus>('/computer/status'),
  computerScreenshot: () =>
    post<{ ok: boolean; artifact_id?: string; url?: string }>('/computer/screenshot'),
  computerKill: () => post<{ ok: boolean }>('/computer/kill'),
  computerResume: () => post<{ ok: boolean }>('/computer/resume'),
  computerCapabilities: () => get<ComputerCapabilities>('/computer/capabilities'),
  computerConfig: () => get<ComputerConfig>('/computer/config'),
  setComputerConfig: (cfg: ComputerConfigUpdate) =>
    post<ComputerConfig>('/computer/config', cfg),
  updateComputerConfig: (patch: ComputerConfigUpdate) =>
    post<ComputerConfig>('/computer/config', patch),
  computerSession: () => get<ComputerSessionStatus>('/computer/session'),
  startComputerSession: (
    goal: string,
    opts?: {
      max_steps?: number;
      max_duration_s?: number;
      confirmed?: boolean;
      thinking?: boolean;
    },
  ) =>
    post<ComputerSessionStartResponse>('/computer/session/start', {
      goal,
      ...(opts ?? {}),
    }),
  steerComputerSession: (prompt: string) =>
    post<ComputerSessionSteerResponse>('/computer/session/steer', { prompt }),
  stopComputerSession: () => post<ComputerSessionStopResponse>('/computer/session/stop'),
  getModelConfig: () => get<ModelConfigDocument>('/config/model'),
  setModelConfig: (cfg: ModelConfigUpdate) => post<ModelConfigDocument>('/config/model', cfg),
  testModelConfig: (probe: ModelProbeRequest = {}) =>
    post<ModelProbeResponse>('/config/model/test', probe),
  getWebConfig: () => get<WebConfig>('/config/web'),
  setWebConfig: (cfg: WebConfig) => post<WebConfig>('/config/web', cfg),
  webConfig: () => get<unknown>('/config/web').then(normalizeWebSearchConfig),
  updateWebConfig: (patch: WebSearchConfigUpdate) =>
    post<unknown>('/config/web', patch).then(normalizeWebSearchConfig),
  testWeb: (req: WebTestRequest) => post<WebTestResponse>('/config/web/test', req),
  getRuntimeConfig: () => get<RuntimeConfig>('/config/runtime'),
  setRuntimeConfig: (cfg: RuntimeConfig) => post<RuntimeConfig>('/config/runtime', cfg),
  browseWorkspaces: (path?: string) =>
    get<WorkspaceBrowse>(path ? `/workspaces/browse?path=${encodeURIComponent(path)}` : '/workspaces/browse'),
  workspaceDiff: (path?: string) =>
    get<WorkspaceDiff>(path ? `/workspace/diff?file=${encodeURIComponent(path)}` : '/workspace/diff'),
  skills: () =>
    get<{ skills: SkillInfo[]; catalog: SkillCatalogItem[] }>('/skills'),
  skillCandidates: () =>
    get<{ candidates: SkillCandidate[] }>('/skills/candidates'),
  promoteSkillCandidate: (slug: string) =>
    post<{ promoted: boolean; slug: string; path?: string }>(
      `/skills/candidates/${encodeURIComponent(slug)}/promote`,
    ),
  installSkill: (payload: { name: string; content: string; description?: string; git_url?: string }) =>
    post<{ ok: boolean; skill?: SkillInfo }>('/skills', payload),
  mcpServers: () =>
    get<{ servers: McpServerInfo[]; presets: McpPreset[] }>('/mcp/servers'),
  addMcpServer: (payload: {
    name: string;
    command: string;
    args?: string[];
    env?: Record<string, string>;
  }) => post<McpServerInfo>('/mcp/servers', payload),
  deleteMcpServer: (id: string) =>
    request<{ ok: boolean }>('DELETE', `/mcp/servers/${encodeURIComponent(id)}`),
  importMcp: (raw: string) =>
    post<ImportMcpResponse>('/mcp/import', { raw }),
  mcpRegistry: (query?: string, limit?: number) => {
    const params = new URLSearchParams();
    if (query && query.trim()) params.set('q', query.trim());
    if (limit) params.set('limit', String(limit));
    const qs = params.toString();
    return get<RegistryResponse>(qs ? `/mcp/registry?${qs}` : '/mcp/registry');
  },
  pairingStart: () => post<PairingInfo>('/pairing/start'),
  pairingComplete: (code: string, deviceName?: string) =>
    post<PairingCompleteResponse>('/pairing/complete', {
      code,
      device_name: deviceName ?? '',
    }),
  relayConfig: () => get<RelayConfig>('/config/relay'),
  updateRelayConfig: (patch: { enabled?: boolean; relay_url?: string }) =>
    post<RelayConfig>('/config/relay', patch),
  infraStatus: () => get<InfraStatus>('/infra/status'),
  infraModels: () => get<{ models: ModelDescriptor[] }>('/infra/models'),
  upsertInfraModel: (model: ModelDescriptor) => post<ModelDescriptor>('/infra/models', model),
  deleteInfraModel: (id: string) =>
    del<{ deleted: boolean; id: string }>(`/infra/models/${encodeURIComponent(id)}`),
  startInfraWorker: (id: string, overrides?: WorkerStartOverrides) =>
    post<WorkerSnapshot>(
      `/infra/workers/${encodeURIComponent(id)}/start`,
      overrides ?? {},
    ),
  stopInfraWorker: (id: string) =>
    post<WorkerSnapshot>(`/infra/workers/${encodeURIComponent(id)}/stop`),
  infraWorkerLogs: (id: string) =>
    get<{ id: string; logs: string[] }>(`/infra/workers/${encodeURIComponent(id)}/logs`),
  routeInfraCapability: (req: CapabilityRequest) =>
    post<RoutingDecision>('/infra/route', req),
  zenpilotSetup: () => get<ZenPilotSetupStatus>('/infra/zenpilot/setup'),
  installZenpilotModels: (target: 'all' | 'vla' | 'asr' = 'all') =>
    post<ZenPilotInstallJob>('/infra/zenpilot/install', { target }),
  dismissZenpilotSetup: () => post<{ dismissed: boolean }>('/infra/zenpilot/dismiss', {}),
};

export interface ZenPilotInstallJob {
  state: 'idle' | 'running' | 'completed' | 'failed';
  target: string | null;
  stage: string;
  progress_pct: number;
  logs: string[];
  error: string | null;
}

export interface ZenPilotSetupStatus {
  should_show_banner: boolean;
  dismissed: boolean;
  vla_installed: boolean;
  asr_installed: boolean;
  all_installed: boolean;
  os: string;
  backend: string;
  recommended_profile: 'local_mlx' | 'local_cuda' | 'cloud_recommended' | string;
  recommendation_reason: string;
  estimated_download_gb: number;
  vla_model_ref: string;
  asr_model_ref: string;
  install_dir: string;
  job: ZenPilotInstallJob;
}

function wsBase(): string {
  if (IS_EMBEDDED_ORIGIN) {
    const scheme = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    return `${scheme}//${window.location.host}${apiBasePrefix()}/ws`;
  }
  return 'ws://127.0.0.1:8787/ws';
}

export type WsMuxFrame = {
  op: string;
  id?: string;
  stream?: string;
  data?: unknown;
  [k: string]: unknown;
};

type WsListener = (frame: WsMuxFrame) => void;

export class WebSocketMux {
  private ws: WebSocket | null = null;
  private listeners = new Set<WsListener>();
  private runId: string | null = null;
  private backoff = 500;
  private reconnectTimer: number | undefined;
  private pingTimer: number | undefined;
  private closed = false;
  private pendingRunSub: string | null = null;

  constructor(private onOpen?: () => void) {
    this.connect();
  }

  private connect() {
    if (this.closed) return;
    const token = getToken();
    const base = wsBase();
    const url = token ? `${base}?token=${encodeURIComponent(token)}` : base;
    const ws = new WebSocket(url);
    this.ws = ws;

    ws.onopen = () => {
      this.backoff = 500;
      if (this.pingTimer) window.clearInterval(this.pingTimer);
      this.pingTimer = window.setInterval(() => {
        if (this.ws && this.ws.readyState === WebSocket.OPEN) {
          this.ws.send('ping');
        }
      }, 25_000);
      this.onOpen?.();
      for (const stream of this.subscribedSnapshots) {
        this.sendFrame({ op: 'subscribe', id: `sub-${stream}`, stream });
      }
      if (this.runId) this.sendFrame({ op: 'subscribe', id: 'sub-run', stream: 'run', run_id: this.runId });
      if (this.pendingRunSub) {
        const run = this.pendingRunSub;
        this.pendingRunSub = null;
        this.sendFrame({ op: 'subscribe', id: 'sub-run', stream: 'run', run_id: run });
      }
    };

    ws.onmessage = (ev) => {
      let frame: WsMuxFrame;
      try {
        frame = JSON.parse(String(ev.data));
      } catch {
        return;
      }
      for (const listener of this.listeners) listener(frame);
    };

    ws.onclose = () => {
      if (this.pingTimer) {
        window.clearInterval(this.pingTimer);
        this.pingTimer = undefined;
      }
      this.ws = null;
      if (this.closed) return;
      const delay = this.backoff;
      this.backoff = Math.min(this.backoff * 2, 8000);
      this.reconnectTimer = window.setTimeout(() => this.connect(), delay);
    };

    ws.onerror = () => {
      ws.close();
    };
  }

  private sendFrame(frame: Record<string, unknown>) {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify(frame));
    }
  }

  onFrame(listener: WsListener): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  private subscribedSnapshots = new Set<string>();

  subscribeSnapshot(stream: 'approvals' | 'jobs') {
    if (this.subscribedSnapshots.has(stream)) return;
    this.subscribedSnapshots.add(stream);
    this.sendFrame({ op: 'subscribe', id: `sub-${stream}`, stream });
  }

  subscribeRun(runId: string, afterSeq?: number) {
    this.runId = runId;
    this.sendFrame({
      op: 'subscribe',
      id: 'sub-run',
      stream: 'run',
      run_id: runId,
      ...(afterSeq !== undefined ? { after_seq: afterSeq } : {}),
    });
  }

  unsubscribeRun() {
    this.runId = null;
    this.sendFrame({ op: 'unsubscribe', id: 'sub-run' });
  }

  resolveApproval(id: string, approved: boolean) {
    this.sendFrame({
      op: 'resolve_approval',
      approval_id: id,
      decision: approved ? 'approved' : 'denied',
    });
  }

  cancelRun(runId: string) {
    this.sendFrame({ op: 'cancel_run', run_id: runId });
  }

  close() {
    this.closed = true;
    window.clearTimeout(this.reconnectTimer);
    this.ws?.close();
    this.ws = null;
  }
}

/** Estimated characters-per-token ratio used for live output-speed display. */
export const LIVE_CHARS_PER_TOKEN = 3.5;
/** Minimum elapsed stream window before a speed estimate is trustworthy. */
export const MIN_SPEED_WINDOW_MS = 350;
/** Minimum streamed characters before a speed estimate is trustworthy. */
export const MIN_SPEED_CHARS = 12;
/** Ceiling for the client-side chars/second heuristic (not exact tokens). */
export const MAX_ESTIMATED_TOKENS_PER_SEC = 600;
/** Ceiling for exact server-reported usage speed. */
export const MAX_REPORTED_TOKENS_PER_SEC = 1000;

export function emptyLiveState(runId: string | null = null): LiveRunState {
  return {
    runId,
    thinking: '',
    isThinking: false,
    streamingText: '',
    isStreaming: false,
    inputTokens: 0,
    outputTokens: 0,
    totalTokens: 0,
    workItems: [],
    error: null,
    streamStartMs: null,
    outputChars: 0,
    tokensPerSec: null,
    stepOutputTokens: 0,
    stepChars: 0,
  };
}

/** Live output-speed estimate from streamed characters and elapsed time. */
export function estimateTokensPerSec(
  startMs: number | null,
  chars: number,
  nowMs = Date.now(),
): number | null {
  if (startMs == null || chars < MIN_SPEED_CHARS) return null;
  const elapsedMs = nowMs - startMs;
  if (elapsedMs < MIN_SPEED_WINDOW_MS) return null;
  const estimate = chars / LIVE_CHARS_PER_TOKEN / (elapsedMs / 1000);
  if (!Number.isFinite(estimate) || estimate <= 0) return null;
  return Math.min(estimate, MAX_ESTIMATED_TOKENS_PER_SEC);
}

/** Server usage speed from exact output tokens; null until the window is measurable. */
export function reportedTokensPerSec(
  startMs: number | null,
  outputTokens: number,
  nowMs = Date.now(),
): number | null {
  if (startMs == null || outputTokens <= 0) return null;
  const elapsedMs = nowMs - startMs;
  if (elapsedMs < MIN_SPEED_WINDOW_MS) return null;
  const speed = outputTokens / (elapsedMs / 1000);
  if (!Number.isFinite(speed) || speed <= 0) return null;
  return Math.min(speed, MAX_REPORTED_TOKENS_PER_SEC);
}

function isValidSpeed(value: number | null | undefined): value is number {
  return value != null && Number.isFinite(value) && value > 0;
}

export function liveTokensPerSec(state: LiveRunState, nowMs = Date.now()): number | null {
  if (!state.isStreaming && state.tokensPerSec != null) return state.tokensPerSec;
  return estimateTokensPerSec(state.streamStartMs, state.stepChars, nowMs) ?? state.tokensPerSec;
}

/** Clears the current generation timer/chars while preserving the last speed. */
function resetGenerationBurst(state: LiveRunState): LiveRunState {
  return {
    ...state,
    streamStartMs: null,
    outputChars: 0,
    stepOutputTokens: 0,
    stepChars: 0,
  };
}

export function applyLiveEvent(state: LiveRunState, ev: any, nowMs = Date.now()): LiveRunState {
  if (!ev || typeof ev !== 'object') return state;

  // Mux frames wrap the run event under `data`; unwrap `{seq, event}` records too.
  const raw =
    ev.op === 'event' && ev.data
      ? ev.data
      : ev.op === 'eof'
        ? { type: 'eof' }
        : ev;
  const inner = raw && raw.event && typeof raw.event === 'object' ? raw.event : raw;
  const type: string = inner.type ?? raw.type ?? '';
  const now = nowMs;

  switch (type) {
    case 'reasoning_delta': {
      const content = String(inner.content ?? '');
      const start = state.streamStartMs ?? now;
      const chars = state.outputChars + content.length;
      const stepChars = state.stepChars + content.length;
      return {
        ...state,
        thinking: state.thinking + content,
        isThinking: true,
        streamStartMs: start,
        outputChars: chars,
        stepChars,
        tokensPerSec: estimateTokensPerSec(start, stepChars, now) ?? state.tokensPerSec,
      };
    }
    case 'model_delta': {
      const content = String(inner.content ?? '');
      const start = state.streamStartMs ?? now;
      const chars = state.outputChars + content.length;
      const stepChars = state.stepChars + content.length;
      return {
        ...state,
        streamingText: state.streamingText + content,
        isThinking: false,
        isStreaming: true,
        streamStartMs: start,
        outputChars: chars,
        stepChars,
        tokensPerSec: estimateTokensPerSec(start, stepChars, now) ?? state.tokensPerSec,
      };
    }
    case 'model_response': {
      const usage = inner.usage && typeof inner.usage === 'object' ? inner.usage : null;
      const reportedOutput = Number(usage?.output_tokens ?? 0);
      // Prefer exact provider tokens for this step; fall back to the burst's
      // own char count when the provider omitted usage.
      const stepTokens = reportedOutput > 0 ? reportedOutput : state.stepOutputTokens;
      const refined =
        (stepTokens > 0
          ? reportedTokensPerSec(state.streamStartMs, stepTokens, now)
          : null) ??
        estimateTokensPerSec(state.streamStartMs, state.stepChars, now) ??
        state.tokensPerSec;
      // A step boundary ends the generation burst; whatever runs next (a tool
      // call or the final answer) must start a fresh timer.
      return {
        ...resetGenerationBurst(state),
        streamingText: String(inner.content ?? ''),
        isThinking: false,
        isStreaming: false,
        tokensPerSec: refined,
      };
    }
    case 'run_started': {
      return {
        ...state,
        runId: inner.run_id?.toString?.() ?? state.runId,
        isStreaming: true,
        streamStartMs: state.streamStartMs ?? now,
      };
    }
    case 'tool_call': {
      const item: WorkItem = {
        id: String(inner.call_id ?? inner.id ?? crypto.randomUUID()),
        name: String(inner.name ?? 'tool'),
        args: inner.args,
        status: 'running',
      };
      // Tool execution is not model generation: stop the speed clock so the
      // next burst measures pure LLM tokens, while keeping the last speed.
      return { ...resetGenerationBurst(state), workItems: [...state.workItems, item] };
    }
    case 'tool_result': {
      const id = String(inner.call_id ?? inner.id ?? '');
      const status = inner.is_error === true || inner.ok === false ? 'error' : 'done';
      const output = String(inner.output ?? '');
      const found = state.workItems.some((w) => w.id === id);
      return {
        ...resetGenerationBurst(state),
        workItems: found
          ? state.workItems.map((w) => (w.id === id ? { ...w, output, status } : w))
          : [...state.workItems, { id, name: 'tool', args: null, output, status }],
      };
    }
    case 'usage':
    case 'token_usage': {
      const usage = inner.usage ?? inner;
      const input = Number(usage.input_tokens ?? 0);
      const output = Number(usage.output_tokens ?? 0);
      const total = Number(usage.total_tokens ?? input + output);
      const outputTokens = output || state.outputTokens;
      // `usage.output_tokens` describes the step that just finished; never
      // divide a cumulative run total by the current step's timer.
      const stepTokens = output > 0 ? output : state.stepOutputTokens;
      const refined = reportedTokensPerSec(state.streamStartMs, stepTokens, now);
      return {
        ...state,
        inputTokens: input || state.inputTokens,
        outputTokens,
        totalTokens: total || state.totalTokens,
        stepOutputTokens: stepTokens,
        tokensPerSec: refined ?? state.tokensPerSec,
      };
    }
    case 'run_completed':
    case 'run_failed':
    case 'run_cancelled':
    case 'eof': {
      const error =
        type === 'run_failed'
          ? String(inner.error ?? 'Run failed')
          : type === 'run_cancelled'
            ? String(inner.error ?? 'Run cancelled')
            : state.error;
      // Keep the last computed speed badge for the completed turn.
      const refined =
        state.tokensPerSec ??
        estimateTokensPerSec(state.streamStartMs, state.outputChars, now) ??
        null;
      return {
        ...state,
        isStreaming: false,
        isThinking: false,
        error,
        tokensPerSec: isValidSpeed(refined) ? refined : null,
      };
    }
    case 'run_resumed':
      return { ...state, isStreaming: true, isThinking: false };
    case 'context_compacted':
    default:
      return state;
  }
}
