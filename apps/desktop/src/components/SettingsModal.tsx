import { useEffect, useRef, useState } from 'react';
import {
  Brain,
  ChevronDown,
  ChevronRight,
  Cpu,
  Globe,
  Palette,
  Smartphone,
  Sparkles,
  X,
} from 'lucide-react';
import QRCode from 'qrcode';
import { InfraPanel } from './InfraPanel';
import {
  api,
  effortLabel,
  modelProfileLabel,
  getToken,
  setToken,
  type MemoryEntry,
  type MemoryPolicy,
  type MemoryProfileView,
  type ModelConfig,
  type ModelConfigDocument,
  type ModelConfigUpdate,
  type ModelProbeRequest,
  type ModelProfile,
  type ModelProfileInput,
  type PairingInfo,
  type RelayConfig,
  type RuntimeConfig,
  type ThemeId,
  type WebTestResponse,
  type WebSearchConfig,
  type WebSearchConfigUpdate,
} from '../api';

export type SettingsSectionId = 'appearance' | 'models' | 'memory' | 'web-search' | 'infra' | 'devices';

export interface SettingsModalProps {
  open: boolean;
  onClose: () => void;
  initialSection?: SettingsSectionId;
  onModelConfigChange?: (cfg: ModelConfig) => void;
  theme?: ThemeId;
  onThemeChange?: (theme: ThemeId) => void;
  deviceToken?: string;
  onDeviceTokenChange?: (token: string) => void;
  /** Exchanges a pairing code entered in the Devices tab for a device token. */
  onPairComplete?: (code: string) => void | Promise<void>;
}

type SectionId = SettingsSectionId;

const THEME_KEY = 'zf_theme';

const THEMES: Array<{
  id: ThemeId;
  label: string;
  colors: [string, string, string];
}> = [
  { id: 'warm-cream', label: 'Warm Cream', colors: ['#E9ECD9', '#F7F8F3', '#2D6A4F'] },
  { id: 'obsidian', label: 'Obsidian Dark', colors: ['#111216', '#14161D', '#60A5FA'] },
  { id: 'midnight', label: 'Midnight Slate', colors: ['#131C31', '#16203A', '#7C9BFF'] },
  { id: 'pure-light', label: 'Pure Light', colors: ['#F4F5F7', '#FFFFFF', '#2563EB'] },
];

const DEFAULT_RELAY_URL = 'https://zenforge-relay.woixuexi1314.workers.dev';

const NAV: Array<{ id: SectionId; label: string; icon: typeof Brain }> = [
  { id: 'appearance', label: 'Appearance', icon: Palette },
  { id: 'models', label: 'Models', icon: Sparkles },
  { id: 'memory', label: 'Memory', icon: Brain },
  { id: 'web-search', label: 'Web Search', icon: Globe },
  { id: 'infra', label: 'Infra', icon: Cpu },
  { id: 'devices', label: 'Devices', icon: Smartphone },
];

const MEMORY_POLICIES: Array<{
  id: MemoryPolicy;
  label: string;
  description: string;
  badge?: string;
}> = [
  {
    id: 'explicit_only',
    label: 'Explicit Only',
    badge: 'Recommended',
    description: 'Only save when you explicitly ask ZenForge to remember something.',
  },
  {
    id: 'auto',
    label: 'Auto',
    description: 'Allow ZenForge to proactively save durable preferences and project decisions.',
  },
  {
    id: 'off',
    label: 'Off',
    description: 'Disable cross-conversation memory injection and tools.',
  },
];

const MEMORY_SCOPES: Array<{ id: string; label: string }> = [
  { id: 'all', label: 'All' },
  { id: 'user', label: 'User' },
  { id: 'project', label: 'Project' },
];

const PROFILE_BUDGETS: number[] = [400, 600, 900, 1200];

type CompactionStrategy = NonNullable<RuntimeConfig['compaction_strategy']>;

const DEFAULT_COMPACTION_STRATEGY: CompactionStrategy = 'hybrid';
const DEFAULT_AUTO_COMPACTION_THRESHOLD = 0.78;

const COMPACTION_STRATEGIES: Array<{ id: CompactionStrategy; label: string }> = [
  { id: 'hybrid', label: 'Hybrid' },
  { id: 'tool_output_prune', label: 'Tool Prune' },
  { id: 'recency_sliding', label: 'Recency Sliding' },
  { id: 'full_overview_summary', label: 'Overview Summary' },
];

const COMPACTION_THRESHOLDS: Array<{ value: number; label: string }> = [
  { value: 0.65, label: '65%' },
  { value: 0.78, label: '78%' },
  { value: 0.85, label: '85%' },
  { value: 0.9, label: '90%' },
];

function formatProfileTimestamp(value?: string | null): string | null {
  if (!value) return null;
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleString();
}

const EFFORT_ORDER: Array<{ value: string; label: string }> = [
  { value: 'off', label: 'Off' },
  { value: 'auto', label: 'Auto' },
  { value: 'low', label: 'Low' },
  { value: 'medium', label: 'Medium' },
  { value: 'high', label: 'High' },
  { value: 'xhigh', label: 'Extra High' },
  { value: 'max', label: 'Max' },
];

const PROVIDER_OPTIONS: Array<{ value: string; label: string }> = [
  { value: 'opencode', label: 'OpenCode' },
  { value: 'openai', label: 'OpenAI-compatible' },
  { value: 'anthropic', label: 'Anthropic' },
  { value: 'fake', label: 'Fake (offline)' },
];

interface ProviderPreset {
  id: string;
  label: string;
  provider: string;
  base_url: string;
  model: string;
}

const PROVIDER_PRESETS: ProviderPreset[] = [
  { id: 'opencode', label: 'OpenCode', provider: 'opencode', base_url: 'https://opencode.ai/zen/v1', model: 'deepseek-v4.1-flash' },
  { id: 'deepseek', label: 'DeepSeek', provider: 'openai', base_url: 'https://api.deepseek.com/v1', model: 'deepseek-chat' },
  { id: 'openai', label: 'OpenAI', provider: 'openai', base_url: 'https://api.openai.com/v1', model: 'gpt-5.4' },
  { id: 'anthropic', label: 'Anthropic', provider: 'anthropic', base_url: 'https://api.anthropic.com', model: 'claude-sonnet-4-5' },
  { id: 'ollama', label: 'Ollama (Local)', provider: 'openai', base_url: 'http://127.0.0.1:11434/v1', model: 'qwen2.5-coder:14b' },
  { id: 'openrouter', label: 'OpenRouter', provider: 'openai', base_url: 'https://openrouter.ai/api/v1', model: 'anthropic/claude-sonnet-4' },
  { id: 'custom', label: 'Custom OpenAI', provider: 'openai', base_url: '', model: '' },
];

interface ProfileDraft {
  id: string;
  name: string;
  provider: string;
  base_url: string;
  model: string;
  api_key: string;
  api_key_set: boolean;
  context_window: string;
}

const DEFAULT_CONTEXT_WINDOW = 1_000_000;

const CONTEXT_WINDOW_PRESETS: Array<{ label: string; value: number }> = [
  { label: '128K', value: 128_000 },
  { label: '200K', value: 200_000 },
  { label: '512K', value: 512_000 },
  { label: '1M', value: 1_000_000 },
  { label: '2M', value: 2_000_000 },
];

function contextWindowValue(draft: ProfileDraft): number {
  const parsed = Number.parseInt(draft.context_window, 10);
  if (!Number.isFinite(parsed) || parsed <= 0) return DEFAULT_CONTEXT_WINDOW;
  return parsed;
}

/** Short badge label for a context window, e.g. `1M ctx`, `200K ctx`, `128K ctx`. */
function contextWindowBadge(tokens?: number): string {
  const value = tokens && tokens > 0 ? tokens : DEFAULT_CONTEXT_WINDOW;
  if (value >= 1_000_000 && value % 1_000_000 === 0) {
    return `${value / 1_000_000}M ctx`;
  }
  if (value >= 1_000) {
    const k = value / 1_000;
    return `${Number.isInteger(k) ? k : k.toFixed(1)}K ctx`;
  }
  return `${value} ctx`;
}

function fromProfile(profile: ModelProfile): ProfileDraft {
  return {
    id: profile.id,
    name: profile.name ?? '',
    provider: profile.provider ?? 'openai',
    base_url: profile.base_url ?? '',
    model: profile.model ?? '',
    api_key: '',
    api_key_set: Boolean(profile.api_key_set),
    context_window: String(profile.context_window ?? DEFAULT_CONTEXT_WINDOW),
  };
}

function fromConfigDocument(cfg: ModelConfig): ProfileDraft[] {
  if (!Array.isArray(cfg.profiles) || cfg.profiles.length === 0) return [];
  const fallbackWindow = cfg.context_window ?? DEFAULT_CONTEXT_WINDOW;
  return cfg.profiles.map((raw, i) => {
    if (typeof raw === 'string') {
      return {
        id: `profile-${i + 1}`,
        name: '',
        provider: 'openai',
        base_url: '',
        model: raw,
        api_key: '',
        api_key_set: false,
        context_window: String(fallbackWindow),
      };
    }
    const obj = raw as Partial<ModelProfile>;
    const id = obj.id || `profile-${i + 1}`;
    return {
      id,
      name: obj.name ?? '',
      provider: obj.provider ?? 'openai',
      base_url: obj.base_url ?? '',
      model: obj.model ?? '',
      api_key: '',
      api_key_set: Boolean(obj.api_key_set),
      context_window: String(obj.context_window ?? fallbackWindow),
    };
  });
}

function profileLabel(draft: ProfileDraft): string {
  return draft.model || draft.name || draft.id;
}

function toProfileInput(draft: ProfileDraft): ModelProfileInput {
  const input: ModelProfileInput = {
    id: draft.id,
    provider: draft.provider,
    base_url: draft.base_url,
    model: draft.model,
    context_window: contextWindowValue(draft),
  };
  if (draft.name.trim()) input.name = draft.name.trim();
  if (draft.api_key.trim()) input.api_key = draft.api_key.trim();
  return input;
}

function seedDraftFromPreset(preset: ProviderPreset, nextId: string): ProfileDraft {
  return {
    id: nextId,
    name: '',
    provider: preset.provider,
    base_url: preset.base_url,
    model: preset.model,
    api_key: '',
    api_key_set: false,
    context_window: String(DEFAULT_CONTEXT_WINDOW),
  };
}

function applyTheme(id: ThemeId) {
  document.documentElement.dataset.theme = id;
  try {
    localStorage.setItem(THEME_KEY, id);
  } catch {
    /* ignore */
  }
}

export function SettingsModal({
  open,
  onClose,
  initialSection,
  onModelConfigChange,
  theme,
  onThemeChange,
  deviceToken,
  onDeviceTokenChange,
  onPairComplete,
}: SettingsModalProps) {
  const [section, setSection] = useState<SectionId>(initialSection ?? 'appearance');
  const [manualPairCode, setManualPairCode] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const [activeTheme, setActiveTheme] = useState<ThemeId>(() => {
    if (theme) return theme;
    try {
      const stored = localStorage.getItem(THEME_KEY);
      if (stored === 'warm-cream' || stored === 'obsidian' || stored === 'midnight' || stored === 'pure-light') {
        return stored;
      }
    } catch {
      /* ignore */
    }
    return 'warm-cream';
  });

  const [profiles, setProfiles] = useState<ProfileDraft[]>([]);
  const [activeProfileId, setActiveProfileId] = useState<string>('');
  const [reasoningEffort, setReasoningEffort] = useState<string>('auto');
  const [supportedEfforts, setSupportedEfforts] = useState<string[]>([]);
  const [modelsLoading, setModelsLoading] = useState(false);
  const [modelsSaving, setModelsSaving] = useState(false);
  const [modelBusyId, setModelBusyId] = useState<string | null>(null);
  const [probeResults, setProbeResults] = useState<
    Record<string, { ok: boolean; message: string }>
  >({});
  const [editorOpen, setEditorOpen] = useState(false);
  const [editorDraft, setEditorDraft] = useState<ProfileDraft | null>(null);
  const [editorTesting, setEditorTesting] = useState(false);
  const [editorTestResult, setEditorTestResult] = useState<{ ok: boolean; message: string } | null>(null);
  const [editingId, setEditingId] = useState<string | null>(null);

  const [web, setWeb] = useState<{
    exa_api_key: string;
    tavily_api_key: string;
    brave_api_key: string;
    jina_fallback: boolean;
    rrf_merge: boolean;
    firecrawl_url: string;
  }>({
    exa_api_key: '',
    tavily_api_key: '',
    brave_api_key: '',
    jina_fallback: false,
    rrf_merge: false,
    firecrawl_url: '',
  });
  const [searchCfg, setSearchCfg] = useState<WebSearchConfig>({
    searxng_url: '',
    has_deepseek_key: false,
    has_tavily_key: false,
    has_brave_key: false,
    has_exa_key: false,
    active_providers: [],
  });
  const [deepseekKey, setDeepseekKey] = useState('');
  const [deepseekClear, setDeepseekClear] = useState(false);
  const [searchSaving, setSearchSaving] = useState(false);
  const [searchFeedback, setSearchFeedback] = useState<{ ok: boolean; message: string } | null>(
    null,
  );
  const [searchKeysOpen, setSearchKeysOpen] = useState(false);
  const [webTestKind, setWebTestKind] = useState<'search' | 'fetch'>('search');
  const [webTestQuery, setWebTestQuery] = useState('rust programming language');
  const [webTestUrl, setWebTestUrl] = useState('https://example.com');
  const [webTesting, setWebTesting] = useState(false);
  const [webTestResult, setWebTestResult] = useState<WebTestResponse | null>(null);
  const [webTestError, setWebTestError] = useState<string | null>(null);

  const [tokenInput, setTokenInput] = useState(() => deviceToken ?? getToken());
  const [pairing, setPairing] = useState<PairingInfo | null>(null);
  const [pairingLoading, setPairingLoading] = useState(false);
  const [relay, setRelay] = useState<RelayConfig | null>(null);
  const [relayUrl, setRelayUrl] = useState(DEFAULT_RELAY_URL);
  const [relayBusy, setRelayBusy] = useState(false);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [relayQrDataUrl, setRelayQrDataUrl] = useState<string>('');

  const [memoryPolicy, setMemoryPolicyState] = useState<MemoryPolicy>('explicit_only');
  const [memoryPolicySaving, setMemoryPolicySaving] = useState(false);
  const [memories, setMemories] = useState<MemoryEntry[]>([]);
  const [memoriesLoading, setMemoriesLoading] = useState(false);
  const [memoryScope, setMemoryScope] = useState('all');
  const [memoryQuery, setMemoryQuery] = useState('');
  const [addingMemory, setAddingMemory] = useState(false);
  const [newMemoryText, setNewMemoryText] = useState('');
  const [newMemoryScope, setNewMemoryScope] = useState('user');
  const [memoryCreating, setMemoryCreating] = useState(false);
  const [deletingMemoryId, setDeletingMemoryId] = useState<string | null>(null);
  const memoryLoadedRef = useRef(false);

  const [memoryProfile, setMemoryProfile] = useState<MemoryProfileView | null>(null);
  const [profileLoading, setProfileLoading] = useState(false);
  const [profileDraft, setProfileDraft] = useState('');
  const [profileMaxChars, setProfileMaxChars] = useState(600);
  const [profileAutoAnalyze, setProfileAutoAnalyze] = useState(false);
  const [profileBusy, setProfileBusy] = useState<
    'save' | 'analyze' | 'reanalyze' | 'clear' | null
  >(null);
  const profileLoadedRef = useRef(false);

  const [runtimeConfig, setRuntimeConfig] = useState<RuntimeConfig>({});
  const [compactionStrategy, setCompactionStrategy] = useState<CompactionStrategy>(
    DEFAULT_COMPACTION_STRATEGY,
  );
  const [autoCompactionThreshold, setAutoCompactionThreshold] = useState<number>(
    DEFAULT_AUTO_COMPACTION_THRESHOLD,
  );
  const [compactionSaving, setCompactionSaving] = useState(false);

  useEffect(() => {
    if (!open) return;
    memoryLoadedRef.current = false;
    profileLoadedRef.current = false;
    setError(null);
    setNotice(null);
    setEditorOpen(false);
    setEditorDraft(null);
    setEditingId(null);
    setEditorTestResult(null);
    setProbeResults({});
    setSection(initialSection ?? 'appearance');
    setTokenInput(deviceToken ?? getToken());

    const loadModels = async () => {
      setModelsLoading(true);
      try {
        const cfg: ModelConfigDocument = await api.getModelConfig();
        const list = fromConfigDocument(cfg);
        setProfiles(list);
        setActiveProfileId(cfg.active_profile || list[0]?.id || '');
        setReasoningEffort(cfg.reasoning_effort || 'auto');
        setSupportedEfforts(Array.isArray(cfg.supported_efforts) ? cfg.supported_efforts : []);
      } catch (err) {
        setError(err instanceof Error ? err.message : String(err));
      } finally {
        setModelsLoading(false);
      }
    };

    const loadWeb = async () => {
      try {
        const cfg = (await api.webConfig()) as WebSearchConfig & {
          jina_fallback?: boolean;
          rrf_merge?: boolean;
          firecrawl_url?: string;
        };
        setSearchCfg({
          searxng_url: cfg.searxng_url ?? '',
          has_deepseek_key: !!cfg.has_deepseek_key,
          has_tavily_key: !!cfg.has_tavily_key,
          has_brave_key: !!cfg.has_brave_key,
          has_exa_key: !!cfg.has_exa_key,
          active_providers: Array.isArray(cfg.active_providers) ? cfg.active_providers : [],
        });
        setWeb((prev) => ({
          ...prev,
          exa_api_key: '',
          tavily_api_key: '',
          brave_api_key: '',
          jina_fallback: !!cfg.jina_fallback,
          rrf_merge: !!cfg.rrf_merge,
          firecrawl_url: cfg.firecrawl_url ?? '',
        }));
        setDeepseekKey('');
        setDeepseekClear(false);
        setSearchFeedback(null);
      } catch {
        // Older servers may not expose the key-free view; keep defaults.
      }
    };

    void loadModels();
    void loadWeb();
  }, [open, deviceToken, initialSection]);

  const fetchMemories = async (scope: string, q: string) => {
    setMemoriesLoading(true);
    try {
      const res = await api.memories(scope, q);
      setMemories(Array.isArray(res.memories) ? res.memories : []);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setMemoriesLoading(false);
    }
  };

  useEffect(() => {
    if (!open || section !== 'memory' || memoryLoadedRef.current) return;
    memoryLoadedRef.current = true;
    api
      .getRuntimeConfig()
      .then((cfg) => {
        setRuntimeConfig(cfg);
        if (cfg.memory_policy) setMemoryPolicyState(cfg.memory_policy);
        if (cfg.compaction_strategy) setCompactionStrategy(cfg.compaction_strategy);
        if (typeof cfg.auto_compaction_threshold === 'number') {
          setAutoCompactionThreshold(cfg.auto_compaction_threshold);
        }
      })
      .catch((err) => setError(err instanceof Error ? err.message : String(err)));
    void fetchMemories('all', '');
  }, [open, section]);

  useEffect(() => {
    if (!open || section !== 'memory' || profileLoadedRef.current) return;
    profileLoadedRef.current = true;
    setProfileLoading(true);
    api
      .memoryProfile()
      .then((profile) => {
        setMemoryProfile(profile);
        setProfileDraft(profile.summary ?? '');
        setProfileMaxChars(profile.max_chars || 600);
        setProfileAutoAnalyze(!!profile.auto_analyze);
      })
      .catch((err) => setError(err instanceof Error ? err.message : String(err)))
      .finally(() => setProfileLoading(false));
  }, [open, section]);

  useEffect(() => {
    if (!open || section !== 'memory' || !memoryLoadedRef.current) return;
    const timer = window.setTimeout(() => {
      void fetchMemories(memoryScope, memoryQuery.trim());
    }, 250);
    return () => window.clearTimeout(timer);
  }, [open, section, memoryScope, memoryQuery]);

  useEffect(() => {
    if (!open || section !== 'devices') return;
    let cancelled = false;
    const load = async () => {
      try {
        const cfg = await api.relayConfig();
        if (cancelled) return;
        setRelay(cfg);
        setRelayUrl(cfg.relay_url || DEFAULT_RELAY_URL);
      } catch {
        // Older servers may not expose the relay endpoint; leave as-is.
      }
    };
    void load();
    return () => {
      cancelled = true;
    };
  }, [open, section]);

  useEffect(() => {
    if (!open || section !== 'devices' || !relay?.enabled) return;
    const poll = () => {
      api
        .relayConfig()
        .then((cfg) => setRelay(cfg))
        .catch(() => {
          // Ignore transient poll errors; next poll retries.
        });
    };
    const initial = window.setTimeout(poll, 450);
    const timer = window.setInterval(poll, 2500);
    return () => {
      window.clearTimeout(initial);
      window.clearInterval(timer);
    };
  }, [open, section, relay?.enabled]);

  // URL encoded into the "Scan on Phone" QR; embeds the one-time pairing code
  // when available so scanning auto-pairs the phone.
  const relayPublicUrl = relay?.public_url ?? '';
  const relayQrTarget = relayPublicUrl
    ? `${relayPublicUrl.replace(/\/+$/, '')}/${
        pairing?.code ? `?pair=${encodeURIComponent(String(pairing.code))}` : ''
      }`
    : '';

  // Render the relay pairing QR locally with `qrcode` (no external network).
  useEffect(() => {
    if (!open || section !== 'devices' || !relayQrTarget) {
      setRelayQrDataUrl('');
      return;
    }
    let cancelled = false;
    QRCode.toDataURL(relayQrTarget, {
      errorCorrectionLevel: 'M',
      margin: 2,
      width: 220,
      color: { dark: '#111216', light: '#FFFFFF' },
    })
      .then((url) => {
        if (!cancelled) setRelayQrDataUrl(url);
      })
      .catch(() => {
        if (!cancelled) setRelayQrDataUrl('');
      });
    return () => {
      cancelled = true;
    };
  }, [open, section, relayQrTarget]);

  if (!open) return null;

  const selectTheme = (id: ThemeId) => {
    setActiveTheme(id);
    applyTheme(id);
    onThemeChange?.(id);
  };

  const applyDocument = (doc: ModelConfigDocument) => {
    setProfiles(fromConfigDocument(doc));
    setActiveProfileId(doc.active_profile || doc.profiles?.[0]?.id || '');
    setReasoningEffort(doc.reasoning_effort || 'auto');
    setSupportedEfforts(Array.isArray(doc.supported_efforts) ? doc.supported_efforts : []);
    onModelConfigChange?.(doc);
  };

  const persistProfiles = async (
    nextProfiles: ProfileDraft[],
    nextActiveId: string,
    nextEffort: string,
    successNotice?: string,
  ) => {
    const payload: ModelConfigUpdate = {
      profiles: nextProfiles.map(toProfileInput),
      active_profile: nextActiveId || nextProfiles[0]?.id,
      reasoning_effort: nextEffort,
    };
    const doc = await api.setModelConfig(payload);
    applyDocument(doc);
    if (successNotice) setNotice(successNotice);
  };

  const activateProfile = async (profile: ProfileDraft) => {
    if (profile.id === activeProfileId) return;
    setModelBusyId(profile.id);
    setError(null);
    setNotice(null);
    try {
      const doc = await api.setModelConfig({ active_profile: profile.id });
      applyDocument(doc);
      setNotice(`Switched to ${profileLabel(profile)}.`);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setModelBusyId(null);
    }
  };

  const deleteProfile = async (profile: ProfileDraft) => {
    if (profiles.length <= 1) return;
    const remaining = profiles.filter((p) => p.id !== profile.id);
    if (remaining.length === 0) return;
    let nextActive = activeProfileId;
    if (profile.id === activeProfileId) {
      nextActive = remaining[0].id;
    }
    setModelBusyId(profile.id);
    setError(null);
    setNotice(null);
    try {
      await persistProfiles(
        remaining,
        nextActive,
        reasoningEffort,
        `Removed ${profileLabel(profile)}.`,
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setModelBusyId(null);
    }
  };

  const testProfile = async (profile: ProfileDraft) => {
    setModelBusyId(profile.id);
    setError(null);
    setNotice(null);
    setProbeResults((prev) => {
      const next = { ...prev };
      delete next[profile.id];
      return next;
    });
    try {
      const res = await api.testModelConfig({ profile_id: profile.id });
      const message = res.ok
        ? res.reply
          ? `✓ ${res.reply}`
          : '✓ Connection OK'
        : res.error || 'Connection failed';
      setProbeResults((prev) => ({ ...prev, [profile.id]: { ok: res.ok, message } }));
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setProbeResults((prev) => ({ ...prev, [profile.id]: { ok: false, message } }));
    } finally {
      setModelBusyId(null);
    }
  };

  const selectEffort = async (effort: string) => {
    setReasoningEffort(effort);
    setError(null);
    setNotice(null);
    try {
      const doc = await api.setModelConfig({ reasoning_effort: effort });
      applyDocument(doc);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const openCreateEditor = (preset?: ProviderPreset) => {
    const usedIds = new Set(profiles.map((p) => p.id));
    let n = profiles.length + 1;
    let id = `profile-${n}`;
    while (usedIds.has(id)) {
      n += 1;
      id = `profile-${n}`;
    }
    const draft = preset
      ? seedDraftFromPreset(preset, id)
      : {
          id,
          name: '',
          provider: 'openai',
          base_url: '',
          model: '',
          api_key: '',
          api_key_set: false,
          context_window: String(DEFAULT_CONTEXT_WINDOW),
        };
    setEditingId(null);
    setEditorDraft(draft);
    setEditorTestResult(null);
    setEditorOpen(true);
    setError(null);
    setNotice(null);
  };

  const openEditEditor = (profile: ProfileDraft) => {
    setEditingId(profile.id);
    setEditorDraft(
      fromProfile({
        ...profile,
        context_window: contextWindowValue(profile),
      }),
    );
    setEditorTestResult(null);
    setEditorOpen(true);
    setError(null);
    setNotice(null);
  };

  const closeEditor = () => {
    setEditorOpen(false);
    setEditorDraft(null);
    setEditingId(null);
    setEditorTestResult(null);
    setEditorTesting(false);
  };

  const updateEditorDraft = (patch: Partial<ProfileDraft>) => {
    setEditorDraft((prev) => (prev ? { ...prev, ...patch } : prev));
    setEditorTestResult(null);
  };

  const buildProbe = (draft: ProfileDraft): ModelProbeRequest => {
    const probe: ModelProbeRequest = {
      provider: draft.provider,
      base_url: draft.base_url,
      model: draft.model,
    };
    if (draft.api_key.trim()) probe.api_key = draft.api_key.trim();
    if (editingId) probe.profile_id = editingId;
    return probe;
  };

  const testEditorConnection = async () => {
    if (!editorDraft) return;
    setEditorTesting(true);
    setEditorTestResult(null);
    try {
      const res = await api.testModelConfig(buildProbe(editorDraft));
      setEditorTestResult({
        ok: res.ok,
        message: res.ok ? res.reply || '✓ Connection OK' : res.error || 'Connection failed',
      });
    } catch (err) {
      setEditorTestResult({
        ok: false,
        message: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setEditorTesting(false);
    }
  };

  const saveEditor = async () => {
    if (!editorDraft) return;
    setModelsSaving(true);
    setError(null);
    setNotice(null);
    try {
      const nextProfiles = editingId
        ? profiles.map((p) => (p.id === editingId ? editorDraft : p))
        : [...profiles, editorDraft];
      const nextActive = editingId ? activeProfileId : editorDraft.id;
      await persistProfiles(
        nextProfiles,
        nextActive,
        reasoningEffort,
        editingId ? `Updated ${profileLabel(editorDraft)}.` : `Added ${profileLabel(editorDraft)}.`,
      );
      closeEditor();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setModelsSaving(false);
    }
  };

  const saveSearchSettings = async () => {
    setSearchSaving(true);
    setSearchFeedback(null);
    try {
      const patch: WebSearchConfigUpdate & {
        jina_fallback: boolean;
        rrf_merge: boolean;
        firecrawl_url: string;
      } = {
        jina_fallback: web.jina_fallback,
        rrf_merge: web.rrf_merge,
        firecrawl_url: web.firecrawl_url.trim(),
      };
      const searxUrl = searchCfg.searxng_url.trim();
      if (searxUrl) patch.searxng_url = searxUrl;
      if (deepseekClear) {
        patch.deepseek_api_key = '';
      } else if (deepseekKey.trim()) {
        patch.deepseek_api_key = deepseekKey.trim();
      }
      // Only include optional keys the user actually typed; blank keeps stored.
      if (web.tavily_api_key.trim()) patch.tavily_api_key = web.tavily_api_key.trim();
      if (web.brave_api_key.trim()) patch.brave_api_key = web.brave_api_key.trim();
      if (web.exa_api_key.trim()) patch.exa_api_key = web.exa_api_key.trim();
      const next = (await api.updateWebConfig(patch)) as WebSearchConfig & {
        jina_fallback?: boolean;
        rrf_merge?: boolean;
        firecrawl_url?: string;
      };
      setSearchCfg({
        searxng_url: next.searxng_url ?? '',
        has_deepseek_key: !!next.has_deepseek_key,
        has_tavily_key: !!next.has_tavily_key,
        has_brave_key: !!next.has_brave_key,
        has_exa_key: !!next.has_exa_key,
        active_providers: Array.isArray(next.active_providers) ? next.active_providers : [],
      });
      setDeepseekKey('');
      setDeepseekClear(false);
      setWeb((prev) => ({
        ...prev,
        exa_api_key: '',
        tavily_api_key: '',
        brave_api_key: '',
        jina_fallback: !!next.jina_fallback,
        rrf_merge: !!next.rrf_merge,
        firecrawl_url: next.firecrawl_url ?? '',
      }));
      setSearchFeedback({ ok: true, message: 'Search settings saved.' });
    } catch (err) {
      setSearchFeedback({
        ok: false,
        message: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setSearchSaving(false);
    }
  };

  const runWebTest = async () => {
    setWebTesting(true);
    setWebTestError(null);
    setWebTestResult(null);
    try {
      const base = {
        searxng_url: searchCfg.searxng_url,
        jina_fallback: web.jina_fallback,
        rrf_merge: web.rrf_merge,
        firecrawl_url: web.firecrawl_url,
      };
      const res = await api.testWeb(
        webTestKind === 'search'
          ? { kind: 'search', query: webTestQuery, ...base }
          : { kind: 'fetch', url: webTestUrl, ...base },
      );
      setWebTestResult(res);
    } catch (err) {
      setWebTestError(err instanceof Error ? err.message : String(err));
    } finally {
      setWebTesting(false);
    }
  };

  const generatePairing = async () => {
    setPairingLoading(true);
    setError(null);
    setNotice(null);
    try {
      const info = await api.pairingStart();
      setPairing(info);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setPairingLoading(false);
    }
  };

  const saveDeviceToken = () => {
    setToken(tokenInput.trim());
    onDeviceTokenChange?.(tokenInput.trim());
    setNotice(tokenInput.trim() ? 'Device token saved.' : 'Device token cleared.');
  };

  const toggleRelay = async (enabled: boolean) => {
    setRelayBusy(true);
    setError(null);
    setNotice(null);
    try {
      const cfg = await api.updateRelayConfig({
        enabled,
        relay_url: relayUrl.trim(),
      });
      setRelay(cfg);
      setRelayUrl(cfg.relay_url ?? relayUrl);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setRelayBusy(false);
    }
  };

  const copyText = async (key: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedKey(key);
      window.setTimeout(() => setCopiedKey((k) => (k === key ? null : k)), 1500);
    } catch {
      // Clipboard may be unavailable in some embedded contexts.
    }
  };

  const selectMemoryPolicy = async (policy: MemoryPolicy) => {
    const prev = memoryPolicy;
    setMemoryPolicyState(policy);
    setMemoryPolicySaving(true);
    setError(null);
    setNotice(null);
    try {
      const next = await api.setRuntimeConfig({ memory_policy: policy });
      setRuntimeConfig(next);
      setNotice('Memory policy saved.');
    } catch (err) {
      setMemoryPolicyState(prev);
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setMemoryPolicySaving(false);
    }
  };

  const saveCompactionConfig = async (patch: {
    compaction_strategy?: CompactionStrategy;
    auto_compaction_threshold?: number;
  }) => {
    const prevStrategy = compactionStrategy;
    const prevThreshold = autoCompactionThreshold;
    if (patch.compaction_strategy !== undefined) setCompactionStrategy(patch.compaction_strategy);
    if (patch.auto_compaction_threshold !== undefined) {
      setAutoCompactionThreshold(patch.auto_compaction_threshold);
    }
    setCompactionSaving(true);
    setError(null);
    setNotice(null);
    try {
      const next = await api.setRuntimeConfig({
        workspace_root: runtimeConfig.workspace_root,
        memory_policy: runtimeConfig.memory_policy ?? memoryPolicy,
        ...patch,
      });
      setRuntimeConfig(next);
      if (next.compaction_strategy) setCompactionStrategy(next.compaction_strategy);
      if (typeof next.auto_compaction_threshold === 'number') {
        setAutoCompactionThreshold(next.auto_compaction_threshold);
      }
      setNotice('Auto-compaction saved.');
    } catch (err) {
      setCompactionStrategy(prevStrategy);
      setAutoCompactionThreshold(prevThreshold);
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setCompactionSaving(false);
    }
  };

  const createMemory = async () => {
    const text = newMemoryText.trim();
    if (!text) return;
    setMemoryCreating(true);
    setError(null);
    setNotice(null);
    try {
      const res = await api.createMemory({ text, scope: newMemoryScope });
      const created = res.memory;
      const shape = memoryScope === 'all' || memoryScope === newMemoryScope;
      const matchesQuery =
        !memoryQuery.trim() ||
        text.toLowerCase().includes(memoryQuery.trim().toLowerCase());
      if (created) {
        if (shape && matchesQuery) {
          setMemories((prev) => [created, ...prev.filter((m) => m.id !== created.id)]);
        }
      } else {
        await fetchMemories(memoryScope, memoryQuery.trim());
      }
      setNewMemoryText('');
      setAddingMemory(false);
      setNotice('Memory saved.');
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setMemoryCreating(false);
    }
  };

  const deleteMemory = async (id: string) => {
    setDeletingMemoryId(id);
    setError(null);
    setNotice(null);
    try {
      await api.deleteMemory(id);
      setMemories((prev) => prev.filter((m) => m.id !== id));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setDeletingMemoryId(null);
    }
  };

  const saveMemoryProfile = async () => {
    setProfileBusy('save');
    setError(null);
    setNotice(null);
    try {
      const next = await api.updateMemoryProfile({
        summary: profileDraft,
        max_chars: profileMaxChars,
        auto_analyze: profileAutoAnalyze,
      });
      setMemoryProfile(next);
      setProfileDraft(next.summary ?? '');
      setProfileMaxChars(next.max_chars || profileMaxChars);
      setProfileAutoAnalyze(!!next.auto_analyze);
      setNotice('Owner profile saved.');
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setProfileBusy(null);
    }
  };

  const analyzeMemoryProfile = async (forceAll: boolean) => {
    setProfileBusy(forceAll ? 'reanalyze' : 'analyze');
    setError(null);
    setNotice(null);
    try {
      const next = await api.analyzeMemoryProfile(forceAll);
      setMemoryProfile(next);
      setProfileDraft(next.summary ?? '');
      setProfileMaxChars(next.max_chars || profileMaxChars);
      setProfileAutoAnalyze(!!next.auto_analyze);
      setNotice(forceAll ? 'Re-analyzed all chats.' : 'Owner profile updated.');
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setProfileBusy(null);
    }
  };

  const clearMemoryProfile = async () => {
    setProfileBusy('clear');
    setError(null);
    setNotice(null);
    try {
      const next = await api.clearMemoryProfile();
      setMemoryProfile(next);
      setProfileDraft(next.summary ?? '');
      setProfileMaxChars(next.max_chars || profileMaxChars);
      setProfileAutoAnalyze(!!next.auto_analyze);
      setNotice('Owner profile cleared.');
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setProfileBusy(null);
    }
  };

  const qrSvg = typeof pairing?.qr_svg === 'string' ? pairing.qr_svg : null;
  // Render the server-provided SVG as an image source rather than raw HTML
  // so untrusted markup/scripts can never execute inside the renderer.
  const qrSrc = qrSvg
    ? `data:image/svg+xml;charset=utf-8,${encodeURIComponent(qrSvg)}`
    : null;
  const lanUrls = Array.isArray(pairing?.lan_urls)
    ? pairing.lan_urls.map(String)
    : typeof pairing?.lan_url === 'string'
      ? [pairing.lan_url]
      : [];
  const pairUrl = typeof pairing?.pair_url === 'string' ? pairing.pair_url : '';

  const relayState = relay?.state ?? 'disabled';
  const relayStatusLabel =
    relayState === 'connected'
      ? 'Connected'
      : relayState === 'connecting'
        ? 'Connecting…'
        : relayState === 'error'
          ? 'Error'
          : 'Off';
  const relayStatusDot =
    relayState === 'connected'
      ? '#22C55E'
      : relayState === 'connecting'
        ? '#F59E0B'
        : relayState === 'error'
          ? '#EF4444'
          : 'var(--text-muted)';
  const relayPairLink =
    relayPublicUrl && pairing?.code
      ? `${relayPublicUrl.replace(/\/+$/, '')}/?pair=${encodeURIComponent(String(pairing.code))}`
      : '';
  const relayMobileLink = relayPublicUrl
    ? `zenforge://connect?url=${encodeURIComponent(relayPublicUrl)}${
        pairing?.code ? `&code=${encodeURIComponent(String(pairing.code))}` : ''
      }`
    : '';

  return (
    <div
      className="zf-modal-backdrop"
      onClick={onClose}
      role="dialog"
      aria-modal="true"
      aria-label="Settings"
    >
      <div className="zf-modal" onClick={(e) => e.stopPropagation()}>
        <nav className="zf-modal-nav">
          <div className="zf-modal-nav-head"
            style={{
              fontSize: 11,
              fontWeight: 600,
              letterSpacing: '0.06em',
              textTransform: 'uppercase',
              color: 'var(--text-muted)',
              padding: '4px 10px 8px',
            }}
          >
            Settings
          </div>
          {NAV.map((item) => {
            const Icon = item.icon;
            return (
              <button
                key={item.id}
                className={`zf-modal-nav-item ${section === item.id ? 'active' : ''}`}
                onClick={() => {
                  setSection(item.id);
                  setNotice(null);
                  setError(null);
                }}
              >
                {Icon && <Icon size={14} strokeWidth={2} />}
                {item.label}
              </button>
            );
          })}
          <div className="zf-rail-spacer" />
          <button className="zf-modal-nav-item zf-modal-close-desktop" onClick={onClose}>
            Close
          </button>
          <button
            type="button"
            className="zf-icon-btn zf-mobile-only zf-modal-close-mobile"
            onClick={onClose}
            aria-label="Close settings"
            title="Close"
          >
            <X size={18} />
          </button>
        </nav>

        <div className="zf-modal-content">
          {error && (
            <div
              style={{
                padding: '8px 10px',
                borderRadius: 8,
                marginBottom: 12,
                fontSize: 12.5,
                border: '1px solid var(--diff-del-text)',
                background: 'var(--diff-del-bg)',
                color: 'var(--diff-del-text)',
              }}
            >
              {error}
            </div>
          )}
          {notice && (
            <div
              style={{
                padding: '8px 10px',
                borderRadius: 8,
                marginBottom: 12,
                fontSize: 12.5,
                border: '1px solid var(--accent)',
                background: 'var(--accent-soft)',
                color: 'var(--accent)',
              }}
            >
              {notice}
            </div>
          )}

          {section === 'appearance' && (
            <>
              <h2 className="zf-modal-title">Appearance</h2>
              <p
                style={{
                  fontSize: 12.5,
                  color: 'var(--text-secondary)',
                  margin: '0 0 14px',
                }}
              >
                Pick a visual theme. Changes apply instantly and persist across
                restarts.
              </p>
              <div className="zf-theme-row">
                {THEMES.map((t) => (
                  <button
                    key={t.id}
                    className={`zf-theme-card ${activeTheme === t.id ? 'active' : ''}`}
                    onClick={() => selectTheme(t.id)}
                    style={{ textAlign: 'left' }}
                  >
                    <span className="zf-theme-swatch">
                      <span style={{ background: t.colors[0] }} />
                      <span style={{ background: t.colors[1] }} />
                      <span style={{ background: t.colors[2] }} />
                    </span>
                    <span>
                      <span style={{ display: 'block', fontWeight: 600, fontSize: 13 }}>
                        {t.label}
                      </span>
                      <span
                        style={{
                          display: 'block',
                          fontSize: 11,
                          color: 'var(--text-muted)',
                        }}
                      >
                        {activeTheme === t.id ? 'Active' : 'Click to apply'}
                      </span>
                    </span>
                  </button>
                ))}
              </div>
            </>
          )}

          {section === 'models' && (
            <>
              <div
                style={{
                  display: 'flex',
                  alignItems: 'baseline',
                  justifyContent: 'space-between',
                  gap: 10,
                  marginBottom: 6,
                }}
              >
                <h2 className="zf-modal-title" style={{ margin: 0 }}>
                  Models
                </h2>
                <button
                  type="button"
                  className="zf-btn primary"
                  onClick={() => openCreateEditor()}
                >
                  + Add Model
                </button>
              </div>
              <p
                style={{
                  fontSize: 12,
                  color: 'var(--text-secondary)',
                  margin: '0 0 14px',
                }}
              >
                Manage provider profiles and switch the active model instantly.
              </p>

              {modelsLoading ? (
                <p style={{ color: 'var(--text-secondary)' }}>Loading profiles…</p>
              ) : (
                <>
                  <div
                    style={{
                      fontSize: 11,
                      fontWeight: 600,
                      letterSpacing: '0.06em',
                      textTransform: 'uppercase',
                      color: 'var(--text-muted)',
                      marginBottom: 8,
                    }}
                  >
                    Configured Models
                  </div>

                  {profiles.length === 0 ? (
                    <div
                      style={{
                        padding: '18px 14px',
                        borderRadius: 12,
                        border: '1px dashed var(--border-color)',
                        color: 'var(--text-secondary)',
                        fontSize: 12.5,
                        marginBottom: 16,
                        textAlign: 'center',
                      }}
                    >
                      No profiles configured. Pick a preset below or add a custom model.
                    </div>
                  ) : (
                    <div
                      style={{
                        display: 'grid',
                        gridTemplateColumns: 'repeat(auto-fill, minmax(240px, 1fr))',
                        gap: 10,
                        marginBottom: 16,
                      }}
                    >
                      {profiles.map((profile) => {
                        const isActive = profile.id === activeProfileId;
                        const busy = modelBusyId === profile.id;
                        const probe = probeResults[profile.id];
                        return (
                          <div
                            key={profile.id}
                            className={`zf-theme-card${isActive ? ' active' : ''}`}
                            style={{
                              alignItems: 'stretch',
                              flexDirection: 'column',
                              gap: 8,
                              padding: 12,
                              transition: 'border-color 120ms ease',
                            }}
                          >
                            <div
                              style={{
                                display: 'flex',
                                alignItems: 'center',
                                gap: 6,
                                flexWrap: 'wrap',
                              }}
                            >
                              <span
                                style={{
                                  fontWeight: 650,
                                  fontSize: 13,
                                  color: 'var(--text-primary)',
                                  overflow: 'hidden',
                                  textOverflow: 'ellipsis',
                                  whiteSpace: 'nowrap',
                                  maxWidth: '100%',
                                }}
                                title={profileLabel(profile)}
                              >
                                {profileLabel(profile)}
                              </span>
                              {isActive && (
                                <span
                                  style={{
                                    fontSize: 10,
                                    fontWeight: 700,
                                    padding: '1px 7px',
                                    borderRadius: 999,
                                    background: 'var(--accent)',
                                    color: 'var(--accent-contrast)',
                                    whiteSpace: 'nowrap',
                                  }}
                                >
                                  Active
                                </span>
                              )}
                              <span
                                style={{
                                  fontSize: 10.5,
                                  fontWeight: 600,
                                  padding: '1px 7px',
                                  borderRadius: 999,
                                  background: 'var(--surface-active)',
                                  color: 'var(--text-secondary)',
                                  textTransform: 'uppercase',
                                  letterSpacing: '0.03em',
                                }}
                              >
                                {profile.provider}
                              </span>
                              <span
                                title="Context window"
                                style={{
                                  fontSize: 10.5,
                                  fontWeight: 600,
                                  padding: '1px 7px',
                                  borderRadius: 999,
                                  background: 'var(--surface-active)',
                                  color: 'var(--text-secondary)',
                                  whiteSpace: 'nowrap',
                                }}
                              >
                                {contextWindowBadge(contextWindowValue(profile))}
                              </span>
                              <span
                                style={{
                                  fontSize: 10.5,
                                  padding: '1px 7px',
                                  borderRadius: 999,
                                  background: profile.api_key_set
                                    ? 'var(--accent-soft)'
                                    : 'var(--surface-active)',
                                  color: profile.api_key_set
                                    ? 'var(--accent)'
                                    : 'var(--text-muted)',
                                  marginLeft: 'auto',
                                  whiteSpace: 'nowrap',
                                }}
                              >
                                {profile.api_key_set ? 'API Key saved ✓' : 'No key'}
                              </span>
                            </div>

                            {profile.name && profile.name !== profileLabel(profile) && (
                              <div
                                style={{
                                  fontSize: 11.5,
                                  color: 'var(--text-secondary)',
                                  overflow: 'hidden',
                                  textOverflow: 'ellipsis',
                                  whiteSpace: 'nowrap',
                                }}
                                title={profile.name}
                              >
                                {profile.name}
                              </div>
                            )}

                            <div
                              style={{
                                fontSize: 11,
                                fontFamily: '"SF Mono", ui-monospace, monospace',
                                color: 'var(--text-muted)',
                                overflow: 'hidden',
                                textOverflow: 'ellipsis',
                                whiteSpace: 'nowrap',
                              }}
                              title={profile.base_url}
                            >
                              {profile.base_url || '—'}
                            </div>

                            {probe && (
                              <div
                                style={{
                                  fontSize: 11.5,
                                  color: probe.ok ? 'var(--accent)' : 'var(--diff-del-text)',
                                  whiteSpace: 'pre-wrap',
                                  wordBreak: 'break-word',
                                }}
                              >
                                {probe.message}
                              </div>
                            )}

                            <div
                              style={{
                                display: 'flex',
                                flexWrap: 'wrap',
                                gap: 6,
                                marginTop: 'auto',
                                paddingTop: 4,
                              }}
                            >
                              {!isActive && (
                                <button
                                  type="button"
                                  className="zf-btn primary"
                                  disabled={busy || modelsSaving}
                                  onClick={() => void activateProfile(profile)}
                                  style={{ padding: '4px 9px', fontSize: 11.5 }}
                                >
                                  {busy ? '…' : 'Use'}
                                </button>
                              )}
                              <button
                                type="button"
                                className="zf-btn"
                                disabled={busy || modelsSaving}
                                onClick={() => openEditEditor(profile)}
                                style={{ padding: '4px 9px', fontSize: 11.5 }}
                              >
                                Edit
                              </button>
                              <button
                                type="button"
                                className="zf-btn"
                                disabled={busy || modelsSaving}
                                onClick={() => void testProfile(profile)}
                                style={{ padding: '4px 9px', fontSize: 11.5 }}
                              >
                                {busy ? 'Testing…' : 'Test'}
                              </button>
                              <button
                                type="button"
                                className="zf-btn"
                                disabled={busy || modelsSaving || profiles.length <= 1}
                                onClick={() => void deleteProfile(profile)}
                                style={{
                                  padding: '4px 9px',
                                  fontSize: 11.5,
                                  color: 'var(--diff-del-text)',
                                  marginLeft: 'auto',
                                }}
                                title={
                                  profiles.length <= 1
                                    ? 'At least one profile is required'
                                    : 'Delete profile'
                                }
                              >
                                Delete
                              </button>
                            </div>
                          </div>
                        );
                      })}
                    </div>
                  )}

                  <div
                    style={{
                      fontSize: 11,
                      fontWeight: 600,
                      letterSpacing: '0.06em',
                      textTransform: 'uppercase',
                      color: 'var(--text-muted)',
                      marginBottom: 8,
                    }}
                  >
                    Reasoning Effort
                  </div>
                  <div
                    style={{
                      display: 'flex',
                      flexWrap: 'wrap',
                      gap: 6,
                      marginBottom: 16,
                    }}
                  >
                    {EFFORT_ORDER.filter((effort) => {
                      if (supportedEfforts.length === 0) return true;
                      return supportedEfforts.includes(effort.value);
                    }).map((effort) => {
                      const active = reasoningEffort === effort.value;
                      return (
                        <button
                          key={effort.value}
                          type="button"
                          onClick={() => void selectEffort(effort.value)}
                          disabled={modelsSaving}
                          style={{
                            padding: '5px 11px',
                            borderRadius: 999,
                            fontSize: 12,
                            fontWeight: active ? 650 : 500,
                            border: `1px solid ${
                              active ? 'var(--accent)' : 'var(--border-color)'
                            }`,
                            background: active
                              ? 'var(--accent-soft)'
                              : 'var(--canvas-bg)',
                            color: active ? 'var(--accent)' : 'var(--text-secondary)',
                            cursor: 'pointer',
                            transition: 'background 120ms ease, border-color 120ms ease',
                          }}
                        >
                          {effortLabel(effort.value)}
                        </button>
                      );
                    })}
                  </div>

                  {editorOpen && editorDraft && (
                    <div
                      style={{
                        border: '1px solid var(--border-color)',
                        borderRadius: 14,
                        padding: 16,
                        background: 'var(--surface-bg)',
                        marginTop: 4,
                      }}
                    >
                      <div
                        style={{
                          display: 'flex',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          marginBottom: 10,
                        }}
                      >
                        <div style={{ fontSize: 13.5, fontWeight: 650 }}>
                          {editingId ? 'Edit Model' : 'Add Model'}
                        </div>
                        <button
                          type="button"
                          className="zf-btn"
                          onClick={closeEditor}
                          style={{ padding: '3px 8px', fontSize: 11.5 }}
                        >
                          Close
                        </button>
                      </div>

                      {!editingId && (
                        <>
                          <div
                            style={{
                              fontSize: 11,
                              fontWeight: 600,
                              letterSpacing: '0.06em',
                              textTransform: 'uppercase',
                              color: 'var(--text-muted)',
                              marginBottom: 6,
                            }}
                          >
                            Quick Presets
                          </div>
                          <div
                            style={{
                              display: 'flex',
                              flexWrap: 'wrap',
                              gap: 6,
                              marginBottom: 14,
                            }}
                          >
                            {PROVIDER_PRESETS.map((preset) => (
                              <button
                                key={preset.id}
                                type="button"
                                className="zf-btn"
                                onClick={() => {
                                  updateEditorDraft({
                                    provider: preset.provider,
                                    base_url: preset.base_url,
                                    model: preset.model,
                                  });
                                }}
                                style={{ padding: '4px 9px', fontSize: 11.5 }}
                              >
                                {preset.label}
                              </button>
                            ))}
                          </div>
                        </>
                      )}

                      <div
                        style={{
                          display: 'grid',
                          gridTemplateColumns: 'repeat(2, minmax(0, 1fr))',
                          gap: '0 10px',
                        }}
                      >
                        <div className="zf-field">
                          <label>Display Name</label>
                          <input
                            value={editorDraft.name}
                            onChange={(e) => updateEditorDraft({ name: e.target.value })}
                            placeholder="e.g. Work Claude"
                          />
                        </div>
                        <div className="zf-field">
                          <label>Provider</label>
                          <select
                            value={editorDraft.provider}
                            onChange={(e) =>
                              updateEditorDraft({ provider: e.target.value })
                            }
                          >
                            {PROVIDER_OPTIONS.map((opt) => (
                              <option key={opt.value} value={opt.value}>
                                {opt.label}
                              </option>
                            ))}
                          </select>
                        </div>
                        <div className="zf-field" style={{ gridColumn: '1 / -1' }}>
                          <label>Base URL</label>
                          <input
                            value={editorDraft.base_url}
                            onChange={(e) =>
                              updateEditorDraft({ base_url: e.target.value })
                            }
                            placeholder="https://api.openai.com/v1"
                          />
                        </div>
                        <div className="zf-field">
                          <label>Model ID</label>
                          <input
                            value={editorDraft.model}
                            onChange={(e) =>
                              updateEditorDraft({ model: e.target.value })
                            }
                            placeholder="gpt-5.4"
                          />
                        </div>
                        <div className="zf-field">
                          <label>API Key</label>
                          <input
                            type="password"
                            value={editorDraft.api_key}
                            onChange={(e) =>
                              updateEditorDraft({ api_key: e.target.value })
                            }
                            placeholder={
                              editingId && editorDraft.api_key_set
                                ? 'Leave blank to keep existing key'
                                : 'sk-…'
                            }
                          />
                        </div>
                        <div className="zf-field" style={{ gridColumn: '1 / -1' }}>
                          <label>Context Window (tokens)</label>
                          <div
                            style={{
                              display: 'flex',
                              alignItems: 'center',
                              gap: 6,
                              flexWrap: 'wrap',
                            }}
                          >
                            <input
                              type="number"
                              min={4096}
                              max={10000000}
                              step={1000}
                              value={editorDraft.context_window}
                              onChange={(e) =>
                                updateEditorDraft({ context_window: e.target.value })
                              }
                              placeholder={String(DEFAULT_CONTEXT_WINDOW)}
                              style={{ flex: '1 1 140px', minWidth: 120 }}
                            />
                            {CONTEXT_WINDOW_PRESETS.map((preset) => {
                              const active =
                                contextWindowValue(editorDraft) === preset.value;
                              return (
                                <button
                                  key={preset.value}
                                  type="button"
                                  onClick={() =>
                                    updateEditorDraft({
                                      context_window: String(preset.value),
                                    })
                                  }
                                  style={{
                                    padding: '4px 9px',
                                    borderRadius: 999,
                                    fontSize: 11.5,
                                    fontWeight: active ? 650 : 500,
                                    border: `1px solid ${
                                      active ? 'var(--accent)' : 'var(--border-color)'
                                    }`,
                                    background: active
                                      ? 'var(--accent-soft)'
                                      : 'var(--canvas-bg)',
                                    color: active
                                      ? 'var(--accent)'
                                      : 'var(--text-secondary)',
                                    cursor: 'pointer',
                                    whiteSpace: 'nowrap',
                                  }}
                                >
                                  {preset.label}
                                </button>
                              );
                            })}
                          </div>
                          <div
                            style={{
                              fontSize: 11,
                              color: 'var(--text-muted)',
                              marginTop: 4,
                            }}
                          >
                            Max context tokens sent to the model. Defaults to 1M (1,000,000).
                          </div>
                        </div>
                      </div>

                      {editorTestResult && (
                        <div
                          style={{
                            padding: '7px 10px',
                            borderRadius: 8,
                            fontSize: 12,
                            marginBottom: 10,
                            border: `1px solid ${
                              editorTestResult.ok
                                ? 'var(--accent)'
                                : 'var(--diff-del-text)'
                            }`,
                            background: editorTestResult.ok
                              ? 'var(--accent-soft)'
                              : 'var(--diff-del-bg)',
                            color: editorTestResult.ok
                              ? 'var(--accent)'
                              : 'var(--diff-del-text)',
                            whiteSpace: 'pre-wrap',
                            wordBreak: 'break-word',
                          }}
                        >
                          {editorTestResult.ok
                            ? `✓ ${editorTestResult.message}`
                            : editorTestResult.message}
                        </div>
                      )}

                      <div
                        style={{
                          display: 'flex',
                          gap: 8,
                          marginTop: 4,
                          flexWrap: 'wrap',
                        }}
                      >
                        <button
                          type="button"
                          className="zf-btn"
                          disabled={editorTesting}
                          onClick={() => void testEditorConnection()}
                        >
                          {editorTesting ? 'Testing…' : 'Test Connection'}
                        </button>
                        <button
                          type="button"
                          className="zf-btn primary"
                          disabled={
                            modelsSaving ||
                            !editorDraft.model.trim() ||
                            !editorDraft.provider.trim()
                          }
                          onClick={() => void saveEditor()}
                        >
                          {modelsSaving ? 'Saving…' : 'Save Model'}
                        </button>
                        <button
                          type="button"
                          className="zf-btn"
                          onClick={closeEditor}
                        >
                          Cancel
                        </button>
                      </div>
                    </div>
                  )}
                </>
              )}
            </>
          )}

          {section === 'memory' && (
            <>
              <h2 className="zf-modal-title">Memory</h2>
              <p
                style={{
                  fontSize: 12.5,
                  color: 'var(--text-secondary)',
                  margin: '0 0 14px',
                }}
              >
                Control how ZenForge stores memory across conversations, and review
                or prune what it has saved.
              </p>

              {(() => {
                const charCount = memoryProfile?.char_count ?? profileDraft.length;
                const liveDraftChars = profileDraft.length;
                const nearCap = profileMaxChars > 0 && liveDraftChars >= profileMaxChars * 0.9;
                const updatedLabel = formatProfileTimestamp(memoryProfile?.updated_at);
                const analyzing =
                  !!memoryProfile?.analyzing ||
                  profileBusy === 'analyze' ||
                  profileBusy === 'reanalyze';
                const anyBusy = profileBusy !== null;
                return (
                  <div
                    style={{
                      border: '1px solid var(--border-color)',
                      borderRadius: 12,
                      background: 'var(--surface-bg)',
                      padding: 14,
                      marginBottom: 20,
                    }}
                  >
                    <div
                      style={{
                        display: 'flex',
                        alignItems: 'flex-start',
                        gap: 10,
                        marginBottom: 10,
                      }}
                    >
                      <div style={{ flex: 1, minWidth: 0 }}>
                        <div style={{ fontSize: 13.5, fontWeight: 650 }}>
                          Owner Profile
                        </div>
                        <div
                          style={{
                            fontSize: 11.5,
                            lineHeight: 1.45,
                            color: 'var(--text-secondary)',
                            marginTop: 2,
                          }}
                        >
                          Autonomously distilled from past chats into a compact portrait
                          so prompts stay lean without bloating context.
                        </div>
                      </div>
                      <span
                        title="Owner profile character budget"
                        style={{
                          flexShrink: 0,
                          fontSize: 11,
                          fontWeight: 600,
                          fontVariantNumeric: 'tabular-nums',
                          padding: '3px 9px',
                          borderRadius: 999,
                          whiteSpace: 'nowrap',
                          border: `1px solid ${nearCap ? 'var(--diff-del-text)' : 'var(--border-color)'}`,
                          background: nearCap ? 'var(--diff-del-bg)' : 'var(--canvas-bg)',
                          color: nearCap ? 'var(--diff-del-text)' : 'var(--text-secondary)',
                        }}
                      >
                        {charCount} / {profileMaxChars} chars
                      </span>
                    </div>

                    <div
                      style={{
                        display: 'flex',
                        flexWrap: 'wrap',
                        alignItems: 'center',
                        gap: 10,
                        marginBottom: 10,
                        fontSize: 11.5,
                        color: 'var(--text-muted)',
                      }}
                    >
                      <span>
                        Analyzed {memoryProfile?.analyzed_count ?? 0} chats
                      </span>
                      {updatedLabel && (
                        <span>· Updated {updatedLabel}</span>
                      )}
                    </div>

                    {memoryProfile?.last_error && (
                      <div
                        style={{
                          padding: '7px 10px',
                          borderRadius: 8,
                          marginBottom: 10,
                          fontSize: 12,
                          border: '1px solid var(--diff-del-text)',
                          background: 'var(--diff-del-bg)',
                          color: 'var(--diff-del-text)',
                        }}
                      >
                        {memoryProfile.last_error}
                      </div>
                    )}

                    {profileLoading ? (
                      <p style={{ color: 'var(--text-secondary)', fontSize: 12.5, margin: '0 0 10px' }}>
                        Loading owner profile…
                      </p>
                    ) : (
                      <>
                        <textarea
                          value={profileDraft}
                          onChange={(e) => setProfileDraft(e.target.value)}
                          maxLength={profileMaxChars}
                          placeholder="ZenForge will distill your owner profile here from past chats…"
                          rows={5}
                          style={{
                            width: '100%',
                            boxSizing: 'border-box',
                            resize: 'vertical',
                            minHeight: 96,
                            padding: '9px 11px',
                            borderRadius: 8,
                            border: '1px solid var(--border-color)',
                            background: 'var(--canvas-bg)',
                            color: 'var(--text-primary)',
                            fontSize: 12.5,
                            lineHeight: 1.5,
                            fontFamily: 'inherit',
                            outline: 'none',
                          }}
                        />
                        <div
                          style={{
                            display: 'flex',
                            justifyContent: 'flex-end',
                            fontSize: 11,
                            fontVariantNumeric: 'tabular-nums',
                            margin: '4px 0 10px',
                            color: nearCap ? 'var(--diff-del-text)' : 'var(--text-muted)',
                          }}
                        >
                          {liveDraftChars} / {profileMaxChars} chars
                        </div>
                      </>
                    )}

                    <div
                      style={{
                        display: 'flex',
                        flexWrap: 'wrap',
                        alignItems: 'center',
                        gap: 10,
                        marginBottom: 10,
                      }}
                    >
                      <span
                        style={{
                          fontSize: 11,
                          fontWeight: 600,
                          letterSpacing: '0.05em',
                          textTransform: 'uppercase',
                          color: 'var(--text-muted)',
                        }}
                      >
                        Character Budget
                      </span>
                      <div style={{ display: 'flex', gap: 4, flexWrap: 'wrap' }}>
                        {PROFILE_BUDGETS.map((budget) => {
                          const active = profileMaxChars === budget;
                          return (
                            <button
                              key={budget}
                              type="button"
                              onClick={() => setProfileMaxChars(budget)}
                              disabled={anyBusy}
                              style={{
                                padding: '4px 10px',
                                borderRadius: 999,
                                fontSize: 12,
                                fontWeight: 500,
                                border: `1px solid ${active ? 'var(--accent)' : 'var(--border-color)'}`,
                                background: active ? 'var(--accent-soft)' : 'var(--canvas-bg)',
                                color: active ? 'var(--accent)' : 'var(--text-secondary)',
                                cursor: 'pointer',
                              }}
                            >
                              {budget}
                            </button>
                          );
                        })}
                      </div>

                      <label
                        style={{
                          display: 'inline-flex',
                          alignItems: 'center',
                          gap: 6,
                          marginLeft: 'auto',
                          fontSize: 12,
                          color: 'var(--text-secondary)',
                          cursor: 'pointer',
                          userSelect: 'none',
                        }}
                      >
                        <input
                          type="checkbox"
                          checked={profileAutoAnalyze}
                          onChange={(e) => setProfileAutoAnalyze(e.target.checked)}
                          disabled={anyBusy}
                          style={{ accentColor: 'var(--accent)' }}
                        />
                        Auto-analyze past chats
                      </label>
                    </div>

                    <div
                      style={{
                        display: 'flex',
                        flexWrap: 'wrap',
                        alignItems: 'center',
                        gap: 8,
                      }}
                    >
                      <button
                        type="button"
                        className="zf-btn primary"
                        disabled={analyzing || anyBusy}
                        onClick={() => void analyzeMemoryProfile(false)}
                      >
                        {analyzing ? 'Analyzing…' : 'Analyze Past Chats'}
                      </button>
                      <button
                        type="button"
                        className="zf-btn"
                        disabled={analyzing || anyBusy}
                        onClick={() => void analyzeMemoryProfile(true)}
                        style={{ fontSize: 12 }}
                      >
                        Re-analyze All
                      </button>
                      <button
                        type="button"
                        className="zf-btn"
                        disabled={anyBusy}
                        onClick={() => void saveMemoryProfile()}
                        style={{ marginLeft: 'auto' }}
                      >
                        {profileBusy === 'save' ? 'Saving…' : 'Save Profile'}
                      </button>
                      <button
                        type="button"
                        className="zf-btn"
                        disabled={anyBusy}
                        onClick={() => void clearMemoryProfile()}
                        style={{
                          color: 'var(--diff-del-text)',
                          borderColor: 'var(--border-color)',
                        }}
                      >
                        {profileBusy === 'clear' ? 'Clearing…' : 'Clear'}
                      </button>
                    </div>
                  </div>
                );
              })()}

              <div
                style={{
                  border: '1px solid var(--border-color)',
                  borderRadius: 12,
                  background: 'var(--surface-bg)',
                  padding: 14,
                  marginBottom: 20,
                }}
              >
                <div style={{ marginBottom: 10 }}>
                  <div style={{ fontSize: 13.5, fontWeight: 650 }}>Auto-Compaction</div>
                  <div
                    style={{
                      fontSize: 11.5,
                      lineHeight: 1.45,
                      color: 'var(--text-secondary)',
                      marginTop: 2,
                    }}
                  >
                    Automatically compresses older context when the window fills up.
                  </div>
                </div>

                <div
                  style={{
                    display: 'flex',
                    flexWrap: 'wrap',
                    alignItems: 'center',
                    gap: 8,
                    marginBottom: 10,
                  }}
                >
                  <span
                    style={{
                      fontSize: 11,
                      fontWeight: 600,
                      letterSpacing: '0.05em',
                      textTransform: 'uppercase',
                      color: 'var(--text-muted)',
                    }}
                  >
                    Strategy
                  </span>
                  <div style={{ display: 'flex', gap: 4, flexWrap: 'wrap' }}>
                    {COMPACTION_STRATEGIES.map((s) => {
                      const active = compactionStrategy === s.id;
                      return (
                        <button
                          key={s.id}
                          type="button"
                          disabled={compactionSaving}
                          onClick={() =>
                            void saveCompactionConfig({ compaction_strategy: s.id })
                          }
                          style={{
                            padding: '4px 10px',
                            borderRadius: 999,
                            fontSize: 12,
                            fontWeight: 500,
                            border: `1px solid ${active ? 'var(--accent)' : 'var(--border-color)'}`,
                            background: active ? 'var(--accent-soft)' : 'var(--canvas-bg)',
                            color: active ? 'var(--accent)' : 'var(--text-secondary)',
                            cursor: 'pointer',
                          }}
                        >
                          {s.label}
                        </button>
                      );
                    })}
                  </div>
                </div>

                <div
                  style={{
                    display: 'flex',
                    flexWrap: 'wrap',
                    alignItems: 'center',
                    gap: 8,
                  }}
                >
                  <span
                    style={{
                      fontSize: 11,
                      fontWeight: 600,
                      letterSpacing: '0.05em',
                      textTransform: 'uppercase',
                      color: 'var(--text-muted)',
                    }}
                  >
                    Trigger
                  </span>
                  <div style={{ display: 'flex', gap: 4, flexWrap: 'wrap' }}>
                    {COMPACTION_THRESHOLDS.map((t) => {
                      const active = autoCompactionThreshold === t.value;
                      return (
                        <button
                          key={t.value}
                          type="button"
                          disabled={compactionSaving}
                          onClick={() =>
                            void saveCompactionConfig({ auto_compaction_threshold: t.value })
                          }
                          style={{
                            padding: '4px 10px',
                            borderRadius: 999,
                            fontSize: 12,
                            fontWeight: 500,
                            fontVariantNumeric: 'tabular-nums',
                            border: `1px solid ${active ? 'var(--accent)' : 'var(--border-color)'}`,
                            background: active ? 'var(--accent-soft)' : 'var(--canvas-bg)',
                            color: active ? 'var(--accent)' : 'var(--text-secondary)',
                            cursor: 'pointer',
                          }}
                        >
                          {t.label}
                        </button>
                      );
                    })}
                  </div>
                </div>
              </div>

              <div
                style={{
                  fontSize: 11,
                  fontWeight: 600,
                  letterSpacing: '0.06em',
                  textTransform: 'uppercase',
                  color: 'var(--text-muted)',
                  margin: '0 0 8px',
                }}
              >
                Memory Policy
              </div>
              <div
                style={{
                  display: 'grid',
                  gridTemplateColumns: 'repeat(3, minmax(0, 1fr))',
                  gap: 10,
                  marginBottom: 20,
                }}
              >
                {MEMORY_POLICIES.map((p) => {
                  const active = memoryPolicy === p.id;
                  return (
                    <button
                      key={p.id}
                      className={`zf-theme-card ${active ? 'active' : ''}`}
                      onClick={() => void selectMemoryPolicy(p.id)}
                      disabled={memoryPolicySaving}
                      style={{
                        textAlign: 'left',
                        alignItems: 'flex-start',
                        flexDirection: 'column',
                        gap: 6,
                        cursor: 'pointer',
                      }}
                    >
                      <span
                        style={{
                          display: 'flex',
                          alignItems: 'center',
                          gap: 6,
                          width: '100%',
                        }}
                      >
                        <span style={{ fontWeight: 600, fontSize: 13 }}>{p.label}</span>
                        {p.badge && (
                          <span
                            style={{
                              fontSize: 10,
                              fontWeight: 600,
                              padding: '1px 6px',
                              borderRadius: 999,
                              background: 'var(--accent-soft)',
                              color: 'var(--accent)',
                              whiteSpace: 'nowrap',
                            }}
                          >
                            {p.badge}
                          </span>
                        )}
                        {active && (
                          <span
                            style={{
                              marginLeft: 'auto',
                              fontSize: 10.5,
                              color: 'var(--accent)',
                              fontWeight: 600,
                            }}
                          >
                            Active
                          </span>
                        )}
                      </span>
                      <span
                        style={{
                          fontSize: 11.5,
                          lineHeight: 1.45,
                          color: 'var(--text-secondary)',
                        }}
                      >
                        {p.description}
                      </span>
                    </button>
                  );
                })}
              </div>

              <div
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: 8,
                  marginBottom: 8,
                }}
              >
                <div
                  style={{
                    fontSize: 11,
                    fontWeight: 600,
                    letterSpacing: '0.06em',
                    textTransform: 'uppercase',
                    color: 'var(--text-muted)',
                  }}
                >
                  Saved Memories
                </div>
                <button
                  className="zf-btn"
                  onClick={() => setAddingMemory((v) => !v)}
                >
                  {addingMemory ? 'Cancel' : '+ Add Memory'}
                </button>
              </div>

              <div
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: 8,
                  marginBottom: 12,
                  flexWrap: 'wrap',
                }}
              >
                <div style={{ display: 'flex', gap: 4 }}>
                  {MEMORY_SCOPES.map((s) => {
                    const active = memoryScope === s.id;
                    return (
                      <button
                        key={s.id}
                        onClick={() => setMemoryScope(s.id)}
                        style={{
                          padding: '4px 10px',
                          borderRadius: 999,
                          fontSize: 12,
                          fontWeight: 500,
                          border: `1px solid ${active ? 'var(--accent)' : 'var(--border-color)'}`,
                          background: active ? 'var(--accent-soft)' : 'var(--surface-bg)',
                          color: active ? 'var(--accent)' : 'var(--text-secondary)',
                          cursor: 'pointer',
                        }}
                      >
                        {s.label}
                      </button>
                    );
                  })}
                </div>
                <input
                  value={memoryQuery}
                  onChange={(e) => setMemoryQuery(e.target.value)}
                  placeholder="Search memories…"
                  style={{
                    flex: 1,
                    minWidth: 140,
                    padding: '6px 10px',
                    borderRadius: 8,
                    border: '1px solid var(--border-color)',
                    background: 'var(--surface-bg)',
                    color: 'var(--text-primary)',
                    fontSize: 12.5,
                    outline: 'none',
                  }}
                />
              </div>

              {addingMemory && (
                <div
                  style={{
                    display: 'flex',
                    gap: 8,
                    alignItems: 'center',
                    padding: 10,
                    borderRadius: 10,
                    border: '1px solid var(--border-color)',
                    background: 'var(--surface-bg)',
                    marginBottom: 12,
                    flexWrap: 'wrap',
                  }}
                >
                  <input
                    value={newMemoryText}
                    onChange={(e) => setNewMemoryText(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' && !memoryCreating && newMemoryText.trim()) {
                        e.preventDefault();
                        void createMemory();
                      }
                    }}
                    placeholder="Something to remember…"
                    autoFocus
                    style={{
                      flex: 1,
                      minWidth: 180,
                      padding: '6px 10px',
                      borderRadius: 8,
                      border: '1px solid var(--border-color)',
                      background: 'var(--canvas-bg)',
                      color: 'var(--text-primary)',
                      fontSize: 12.5,
                      outline: 'none',
                    }}
                  />
                  <select
                    value={newMemoryScope}
                    onChange={(e) => setNewMemoryScope(e.target.value)}
                    style={{
                      padding: '6px 8px',
                      borderRadius: 8,
                      border: '1px solid var(--border-color)',
                      background: 'var(--canvas-bg)',
                      color: 'var(--text-primary)',
                      fontSize: 12.5,
                    }}
                  >
                    <option value="user">user</option>
                    <option value="project">project</option>
                  </select>
                  <button
                    className="zf-btn primary"
                    disabled={memoryCreating || !newMemoryText.trim()}
                    onClick={() => void createMemory()}
                  >
                    {memoryCreating ? 'Saving…' : 'Save'}
                  </button>
                </div>
              )}

              {memoriesLoading ? (
                <p style={{ color: 'var(--text-secondary)', fontSize: 12.5 }}>
                  Loading memories…
                </p>
              ) : memories.length === 0 ? (
                <div
                  style={{
                    padding: '24px 16px',
                    borderRadius: 12,
                    border: '1px dashed var(--border-color)',
                    background: 'var(--surface-bg)',
                    textAlign: 'center',
                  }}
                >
                  <div
                    style={{
                      display: 'inline-flex',
                      alignItems: 'center',
                      justifyContent: 'center',
                      width: 36,
                      height: 36,
                      borderRadius: 10,
                      background: 'var(--accent-soft)',
                      color: 'var(--accent)',
                      marginBottom: 8,
                    }}
                  >
                    <Brain size={18} strokeWidth={2} />
                  </div>
                  <div style={{ fontSize: 13, fontWeight: 600, marginBottom: 4 }}>
                    No saved memories
                  </div>
                  <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                    {memoryQuery.trim()
                      ? 'No memories match your search.'
                      : 'Ask ZenForge to remember something, or add one manually above.'}
                  </div>
                </div>
              ) : (
                <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                  {memories.map((entry) => {
                    const isDeleting = deletingMemoryId === entry.id;
                    return (
                      <div
                        key={entry.id}
                        style={{
                          display: 'flex',
                          gap: 10,
                          alignItems: 'flex-start',
                          padding: '10px 12px',
                          borderRadius: 10,
                          border: '1px solid var(--border-color)',
                          background: 'var(--surface-bg)',
                        }}
                      >
                        <div style={{ flex: 1, minWidth: 0 }}>
                          <div
                            style={{
                              fontSize: 12.5,
                              color: 'var(--text-primary)',
                              lineHeight: 1.45,
                              whiteSpace: 'pre-wrap',
                              wordBreak: 'break-word',
                            }}
                          >
                            {entry.text}
                          </div>
                          <div
                            style={{
                              display: 'flex',
                              flexWrap: 'wrap',
                              gap: 5,
                              marginTop: 6,
                              alignItems: 'center',
                            }}
                          >
                            <span
                              style={{
                                fontSize: 10.5,
                                fontWeight: 600,
                                padding: '1px 7px',
                                borderRadius: 999,
                                textTransform: 'uppercase',
                                letterSpacing: '0.03em',
                                background: 'var(--accent-soft)',
                                color: 'var(--accent)',
                              }}
                            >
                              {entry.scope}
                            </span>
                            {entry.project && (
                              <span
                                style={{
                                  fontSize: 10.5,
                                  padding: '1px 7px',
                                  borderRadius: 999,
                                  border: '1px solid var(--border-color)',
                                  color: 'var(--text-secondary)',
                                  background: 'var(--canvas-bg)',
                                }}
                              >
                                {entry.project}
                              </span>
                            )}
                            {Array.isArray(entry.tags) &&
                              entry.tags.map((tag) => (
                                <span
                                  key={tag}
                                  style={{
                                    fontSize: 10.5,
                                    padding: '1px 7px',
                                    borderRadius: 999,
                                    color: 'var(--text-muted)',
                                    background: 'var(--canvas-bg)',
                                    border: '1px solid var(--border-color)',
                                  }}
                                >
                                  #{tag}
                                </span>
                              ))}
                          </div>
                        </div>
                        <button
                          className="zf-btn"
                          disabled={isDeleting}
                          onClick={() => void deleteMemory(entry.id)}
                          style={{
                            flexShrink: 0,
                            color: 'var(--diff-del-text)',
                            borderColor: 'var(--border-color)',
                          }}
                        >
                          {isDeleting ? '…' : 'Delete'}
                        </button>
                      </div>
                    );
                  })}
                </div>
              )}
            </>
          )}

          {section === 'web-search' && (
            <>
              <h2 className="zf-modal-title">Web Search</h2>
              <p
                style={{
                  fontSize: 12.5,
                  color: 'var(--text-secondary)',
                  margin: '0 0 14px',
                }}
              >
                Free multi-source search works out of the box. Add a DeepSeek API key
                or local SearXNG URL for higher accuracy.
              </p>

              <div
                style={{
                  fontSize: 11,
                  fontWeight: 600,
                  letterSpacing: '0.06em',
                  textTransform: 'uppercase',
                  color: 'var(--text-muted)',
                  margin: '0 0 8px',
                }}
              >
                Active Providers
              </div>
              <div
                style={{
                  display: 'flex',
                  flexWrap: 'wrap',
                  gap: 6,
                  marginBottom: 20,
                }}
              >
                {(searchCfg.active_providers.length > 0
                  ? searchCfg.active_providers
                  : ['Bing RSS']
                ).map((provider) => (
                  <span
                    key={provider}
                    style={{
                      fontSize: 11,
                      fontWeight: 550,
                      padding: '2px 9px',
                      borderRadius: 999,
                      border: '1px solid var(--border-color)',
                      background: 'var(--surface-bg)',
                      color: 'var(--text-secondary)',
                      whiteSpace: 'nowrap',
                    }}
                  >
                    {provider}
                  </span>
                ))}
              </div>

              <div className="zf-field">
                <label>
                  DeepSeek Search API Key
                  {searchCfg.has_deepseek_key && !deepseekClear && (
                    <span
                      style={{
                        marginLeft: 6,
                        fontSize: 10.5,
                        fontWeight: 600,
                        padding: '1px 7px',
                        borderRadius: 999,
                        background: 'var(--accent-soft)',
                        color: 'var(--accent)',
                      }}
                    >
                      Configured
                    </span>
                  )}
                </label>
                <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
                  <input
                    type="password"
                    style={{ flex: 1, minWidth: 0 }}
                    value={deepseekKey}
                    disabled={deepseekClear}
                    onChange={(e) => setDeepseekKey(e.target.value)}
                    placeholder="sk-..."
                  />
                  {searchCfg.has_deepseek_key && (
                    <button
                      type="button"
                      className="zf-btn"
                      style={{ flexShrink: 0 }}
                      onClick={() => {
                        setDeepseekClear((v) => !v);
                        setDeepseekKey('');
                      }}
                    >
                      {deepseekClear ? 'Undo' : 'Clear'}
                    </button>
                  )}
                </div>
              </div>

              <div className="zf-field">
                <label>SearXNG URL</label>
                <input
                  value={searchCfg.searxng_url}
                  onChange={(e) =>
                    setSearchCfg((prev) => ({ ...prev, searxng_url: e.target.value }))
                  }
                  placeholder="http://127.0.0.1:8080"
                />
              </div>

              <button
                type="button"
                className="zf-btn"
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: 6,
                  margin: '2px 0 12px',
                }}
                onClick={() => setSearchKeysOpen((v) => !v)}
                aria-expanded={searchKeysOpen}
              >
                {searchKeysOpen ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                Advanced (Optional)
              </button>

              {searchKeysOpen && (
                <div style={{ marginBottom: 4 }}>
                  <div className="zf-field">
                    <label>
                      Tavily API Key
                      {searchCfg.has_tavily_key && (
                        <span
                          style={{
                            marginLeft: 6,
                            fontSize: 10.5,
                            fontWeight: 600,
                            color: 'var(--accent)',
                          }}
                        >
                          Configured
                        </span>
                      )}
                    </label>
                    <input
                      type="password"
                      value={web.tavily_api_key}
                      onChange={(e) =>
                        setWeb((prev) => ({ ...prev, tavily_api_key: e.target.value }))
                      }
                      placeholder="tvly-…"
                    />
                  </div>
                  <div className="zf-field">
                    <label>
                      Brave API Key
                      {searchCfg.has_brave_key && (
                        <span
                          style={{
                            marginLeft: 6,
                            fontSize: 10.5,
                            fontWeight: 600,
                            color: 'var(--accent)',
                          }}
                        >
                          Configured
                        </span>
                      )}
                    </label>
                    <input
                      type="password"
                      value={web.brave_api_key}
                      onChange={(e) =>
                        setWeb((prev) => ({ ...prev, brave_api_key: e.target.value }))
                      }
                      placeholder="BSA…"
                    />
                  </div>
                  <div className="zf-field">
                    <label>
                      Exa API Key
                      {searchCfg.has_exa_key && (
                        <span
                          style={{
                            marginLeft: 6,
                            fontSize: 10.5,
                            fontWeight: 600,
                            color: 'var(--accent)',
                          }}
                        >
                          Configured
                        </span>
                      )}
                    </label>
                    <input
                      type="password"
                      value={web.exa_api_key}
                      onChange={(e) =>
                        setWeb((prev) => ({ ...prev, exa_api_key: e.target.value }))
                      }
                      placeholder="exa_…"
                    />
                  </div>
                  <label
                    style={{
                      display: 'flex',
                      alignItems: 'center',
                      gap: 8,
                      fontSize: 12.5,
                      marginBottom: 10,
                      cursor: 'pointer',
                    }}
                  >
                    <input
                      type="checkbox"
                      checked={web.jina_fallback}
                      onChange={(e) =>
                        setWeb((prev) => ({ ...prev, jina_fallback: e.target.checked }))
                      }
                    />
                    <span>Jina Reader fallback</span>
                  </label>
                  <div className="zf-field">
                    <label>Firecrawl URL</label>
                    <input
                      value={web.firecrawl_url}
                      onChange={(e) =>
                        setWeb((prev) => ({ ...prev, firecrawl_url: e.target.value }))
                      }
                      placeholder="http://127.0.0.1:3002 (optional)"
                    />
                  </div>
                </div>
              )}

              <div
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: 10,
                  marginBottom: 20,
                }}
              >
                <button
                  className="zf-btn primary"
                  disabled={searchSaving}
                  onClick={saveSearchSettings}
                >
                  {searchSaving ? 'Saving…' : 'Save Search Settings'}
                </button>
                {searchFeedback && (
                  <span
                    style={{
                      fontSize: 12,
                      color: searchFeedback.ok
                        ? 'var(--accent)'
                        : 'var(--diff-del-text)',
                    }}
                  >
                    {searchFeedback.message}
                  </span>
                )}
              </div>

              {/* Live test box */}
              <div
                style={{
                  padding: 14,
                  borderRadius: 12,
                  border: '1px solid var(--border-color)',
                  background: 'var(--surface-bg)',
                }}
              >
                <div
                  style={{
                    fontSize: 11,
                    fontWeight: 600,
                    letterSpacing: '0.06em',
                    textTransform: 'uppercase',
                    color: 'var(--text-muted)',
                    margin: '0 0 10px',
                  }}
                >
                  Live Test
                </div>
                <div style={{ display: 'flex', gap: 8, marginBottom: 10 }}>
                  <button
                    className={`zf-btn ${webTestKind === 'search' ? 'primary' : ''}`}
                    onClick={() => {
                      setWebTestKind('search');
                      setWebTestResult(null);
                      setWebTestError(null);
                    }}
                  >
                    Test Search
                  </button>
                  <button
                    className={`zf-btn ${webTestKind === 'fetch' ? 'primary' : ''}`}
                    onClick={() => {
                      setWebTestKind('fetch');
                      setWebTestResult(null);
                      setWebTestError(null);
                    }}
                  >
                    Test Fetch URL
                  </button>
                </div>
                {webTestKind === 'search' ? (
                  <div className="zf-field">
                    <label>Query</label>
                    <input
                      value={webTestQuery}
                      onChange={(e) => setWebTestQuery(e.target.value)}
                      placeholder="rust programming language"
                    />
                  </div>
                ) : (
                  <div className="zf-field">
                    <label>URL</label>
                    <input
                      value={webTestUrl}
                      onChange={(e) => setWebTestUrl(e.target.value)}
                      placeholder="https://example.com"
                    />
                  </div>
                )}
                <div style={{ display: 'flex', gap: 8, marginTop: 4, marginBottom: 12 }}>
                  <button
                    className="zf-btn primary"
                    disabled={webTesting}
                    onClick={runWebTest}
                  >
                    {webTesting
                      ? 'Testing…'
                      : webTestKind === 'search'
                        ? 'Run Search Test'
                        : 'Run Fetch Test'}
                  </button>
                </div>

                {webTestError && (
                  <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                    {webTestError}
                  </div>
                )}

                {webTestResult && (
                  <div
                    style={{
                      fontSize: 12,
                      borderTop: '1px solid var(--border-color)',
                      paddingTop: 10,
                    }}
                  >
                    {webTestResult.ok ? (
                      webTestKind === 'search' ? (
                        <>
                          <div
                            style={{
                              fontSize: 11.5,
                              color: 'var(--text-secondary)',
                              marginBottom: 8,
                            }}
                          >
                            {webTestResult.count} result(s) · provider:{' '}
                            {webTestResult.provider || 'none'} ·{' '}
                            {webTestResult.elapsed_ms} ms
                          </div>
                          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                            {webTestResult.results.map((r, i) => (
                              <div key={`${r.url}-${i}`}>
                                <div style={{ fontWeight: 600 }}>{r.title || r.url}</div>
                                <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                                  {r.url}
                                </div>
                                {r.snippet && (
                                  <div style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>
                                    {r.snippet}
                                  </div>
                                )}
                              </div>
                            ))}
                          </div>
                        </>
                      ) : (
                        <>
                          <div
                            style={{
                              fontSize: 11.5,
                              color: 'var(--text-secondary)',
                              marginBottom: 8,
                            }}
                          >
                            extractor: {webTestResult.extractor || 'l1-native'} ·{' '}
                            {webTestResult.chars} chars · {webTestResult.elapsed_ms} ms
                            {webTestResult.title ? ` · ${webTestResult.title}` : ''}
                          </div>
                          <pre
                            style={{
                              fontSize: 11.5,
                              lineHeight: 1.5,
                              whiteSpace: 'pre-wrap',
                              wordBreak: 'break-word',
                              margin: 0,
                              maxHeight: 240,
                              overflowY: 'auto',
                              color: 'var(--text-secondary)',
                            }}
                          >
                            {webTestResult.preview_markdown || '(empty)'}
                          </pre>
                        </>
                      )
                    ) : (
                      <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                        Failed after {webTestResult.elapsed_ms} ms:{' '}
                        {webTestResult.error || 'unknown error'}
                      </div>
                    )}
                  </div>
                )}
              </div>
            </>
          )}

          {section === 'infra' && <InfraPanel />}

          {section === 'devices' && (
            <>
              <h2 className="zf-modal-title">Devices</h2>
              <p
                style={{
                  fontSize: 12.5,
                  color: 'var(--text-secondary)',
                  margin: '0 0 14px',
                }}
              >
                Pair mobile or remote clients with this desktop runtime.
              </p>

              {/* Remote Access (Cloudflare Relay) */}
              <div
                style={{
                  padding: 14,
                  border: '1px solid var(--border-color)',
                  borderRadius: 12,
                  background: 'var(--surface-bg)',
                  marginBottom: 16,
                }}
              >
                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    gap: 8,
                    marginBottom: 6,
                  }}
                >
                  <div
                    style={{
                      fontSize: 11,
                      fontWeight: 600,
                      letterSpacing: '0.06em',
                      textTransform: 'uppercase',
                      color: 'var(--text-muted)',
                    }}
                  >
                    Remote Access (Cloudflare Relay)
                  </div>
                  <span
                    style={{
                      display: 'inline-flex',
                      alignItems: 'center',
                      gap: 6,
                      fontSize: 11,
                      fontWeight: 600,
                      padding: '2px 9px',
                      borderRadius: 999,
                      border: '1px solid var(--border-color)',
                      background: 'var(--surface-bg)',
                      color: 'var(--text-secondary)',
                      whiteSpace: 'nowrap',
                    }}
                  >
                    <span
                      style={{
                        width: 7,
                        height: 7,
                        borderRadius: '50%',
                        background: relayStatusDot,
                        display: 'inline-block',
                      }}
                    />
                    {relayStatusLabel}
                  </span>
                </div>
                <p
                  style={{
                    fontSize: 12,
                    color: 'var(--text-secondary)',
                    margin: '0 0 12px',
                  }}
                >
                  Expose this runtime over HTTPS through an outbound Cloudflare Relay so mobile
                  browsers and native iOS/Android clients can connect from anywhere.
                </p>

                {relay?.host_id && (
                  <div style={{ fontSize: 11.5, color: 'var(--text-muted)', marginBottom: 10 }}>
                    Host ID:{' '}
                    <span
                      style={{
                        fontFamily: '"SF Mono", ui-monospace, monospace',
                        color: 'var(--text-secondary)',
                        wordBreak: 'break-all',
                      }}
                    >
                      {relay.host_id}
                    </span>
                  </div>
                )}

                <div className="zf-field">
                  <label>Relay URL</label>
                  <input
                    value={relayUrl}
                    onChange={(e) => setRelayUrl(e.target.value)}
                    placeholder={DEFAULT_RELAY_URL}
                    disabled={relay?.enabled && relayState !== 'error'}
                  />
                </div>

                <div style={{ display: 'flex', gap: 8, marginBottom: relayPublicUrl ? 12 : 0 }}>
                  {relay?.enabled ? (
                    <button
                      type="button"
                      className="zf-btn"
                      disabled={relayBusy}
                      onClick={() => void toggleRelay(false)}
                    >
                      {relayBusy ? 'Working…' : 'Disconnect'}
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="zf-btn primary"
                      disabled={relayBusy}
                      onClick={() => void toggleRelay(true)}
                    >
                      {relayBusy ? 'Connecting…' : 'Enable & Connect'}
                    </button>
                  )}
                </div>

                {relayState === 'error' && relay?.last_error && (
                  <div
                    style={{
                      fontSize: 12,
                      color: 'var(--diff-del-text)',
                      background: 'var(--diff-del-bg)',
                      border: '1px solid var(--border-color)',
                      borderRadius: 8,
                      padding: '8px 10px',
                      marginTop: 10,
                      wordBreak: 'break-word',
                    }}
                  >
                    {relay.last_error}
                  </div>
                )}

                {relayPublicUrl && (
                  <div style={{ marginTop: 12, display: 'flex', flexDirection: 'column', gap: 10 }}>
                    <div>
                      <div
                        style={{
                          fontSize: 11,
                          color: 'var(--text-muted)',
                          marginBottom: 4,
                        }}
                      >
                        Remote HTTPS URL
                      </div>
                      <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
                        <span
                          style={{
                            flex: 1,
                            minWidth: 0,
                            fontSize: 12,
                            fontFamily: '"SF Mono", ui-monospace, monospace',
                            color: 'var(--text-secondary)',
                            wordBreak: 'break-all',
                          }}
                        >
                          {relayPublicUrl}
                        </span>
                        <button
                          type="button"
                          className="zf-btn"
                          style={{ flexShrink: 0 }}
                          onClick={() => void copyText('url', relayPublicUrl)}
                        >
                          {copiedKey === 'url' ? 'Copied' : 'Copy'}
                        </button>
                        <button
                          type="button"
                          className="zf-btn"
                          style={{ flexShrink: 0 }}
                          onClick={() => void copyText('mobile-link', relayMobileLink)}
                        >
                          {copiedKey === 'mobile-link' ? 'Copied!' : 'Copy Mobile Link'}
                        </button>
                      </div>
                    </div>

                    {relayPairLink && (
                      <div>
                        <div
                          style={{
                            fontSize: 11,
                            color: 'var(--text-muted)',
                            marginBottom: 4,
                          }}
                        >
                          Remote Pairing Link
                        </div>
                        <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
                          <a
                            href={relayPairLink}
                            target="_blank"
                            rel="noreferrer noopener"
                            style={{
                              flex: 1,
                              minWidth: 0,
                              fontSize: 12,
                              fontFamily: '"SF Mono", ui-monospace, monospace',
                              color: 'var(--accent)',
                              wordBreak: 'break-all',
                            }}
                          >
                            {relayPairLink}
                          </a>
                          <button
                            type="button"
                            className="zf-btn"
                            style={{ flexShrink: 0 }}
                            onClick={() => void copyText('pair', relayPairLink)}
                          >
                            {copiedKey === 'pair' ? 'Copied' : 'Copy'}
                          </button>
                        </div>
                      </div>
                    )}

                    {/* Scan on Phone: scannable QR encoding the relay URL
                        (with `?pair=<code>` once a code is generated). */}
                    <div
                      style={{
                        display: 'flex',
                        gap: 16,
                        alignItems: 'flex-start',
                        flexWrap: 'wrap',
                        padding: 14,
                        border: '1px solid var(--border-color)',
                        borderRadius: 12,
                        background: 'var(--surface-bg)',
                      }}
                    >
                      <div
                        style={{
                          width: 168,
                          height: 168,
                          flexShrink: 0,
                          background: '#FFFFFF',
                          borderRadius: 10,
                          padding: 8,
                          border: '1px solid var(--border-color)',
                          display: 'flex',
                          alignItems: 'center',
                          justifyContent: 'center',
                        }}
                      >
                        {relayQrDataUrl ? (
                          <img
                            src={relayQrDataUrl}
                            alt="Scan on phone QR code"
                            style={{
                              width: '100%',
                              height: '100%',
                              display: 'block',
                              objectFit: 'contain',
                            }}
                          />
                        ) : (
                          <span
                            style={{
                              fontSize: 11,
                              color: 'var(--text-muted)',
                              textAlign: 'center',
                            }}
                          >
                            Generating…
                          </span>
                        )}
                      </div>
                      <div style={{ flex: 1, minWidth: 180 }}>
                        <div
                          style={{
                            fontSize: 13,
                            fontWeight: 600,
                            marginBottom: 4,
                          }}
                        >
                          Scan on Phone
                        </div>
                        <p
                          style={{
                            fontSize: 12,
                            color: 'var(--text-secondary)',
                            margin: '0 0 10px',
                            lineHeight: 1.45,
                          }}
                        >
                          Point your phone camera at this QR to open ZenForge over the
                          relay.{' '}
                          {pairing?.code
                            ? 'Scanning auto-pairs this device with the embedded one-time code.'
                            : 'Add a fresh pairing code to embed auto-pairing.'}
                        </p>
                        {pairing?.code ? (
                          <div
                            style={{
                              fontSize: 12,
                              color: 'var(--text-secondary)',
                              marginBottom: 10,
                            }}
                          >
                            Pairing code:{' '}
                            <span
                              style={{
                                fontFamily: '"SF Mono", ui-monospace, monospace',
                                fontWeight: 700,
                                letterSpacing: '0.14em',
                                color: 'var(--text-primary)',
                              }}
                            >
                              {String(pairing.code)}
                            </span>
                          </div>
                        ) : null}
                        <button
                          type="button"
                          className="zf-btn primary"
                          disabled={pairingLoading}
                          onClick={generatePairing}
                        >
                          {pairingLoading
                            ? 'Generating…'
                            : pairing?.code
                              ? 'Refresh Pair Code'
                              : 'Generate Pair QR'}
                        </button>
                      </div>
                    </div>
                  </div>
                )}
              </div>

              <div style={{ display: 'flex', gap: 8, marginBottom: 16 }}>
                <button
                  className="zf-btn primary"
                  disabled={pairingLoading}
                  onClick={generatePairing}
                >
                  {pairingLoading ? 'Generating…' : 'Generate Pairing QR'}
                </button>
              </div>

              {pairing && (
                <div
                  style={{
                    display: 'flex',
                    gap: 18,
                    alignItems: 'flex-start',
                    flexWrap: 'wrap',
                    padding: 14,
                    border: '1px solid var(--border-color)',
                    borderRadius: 12,
                    background: 'var(--surface-bg)',
                    marginBottom: 16,
                  }}
                >
                  {qrSrc && (
                    <div style={{ display: 'flex', flexDirection: 'column', gap: 8, width: 180 }}>
                      <div
                        style={{
                          width: 180,
                          height: 180,
                          background: '#FFFFFF',
                          borderRadius: 10,
                          padding: 8,
                          border: '1px solid var(--border-color)',
                        }}
                      >
                        <img
                          src={qrSrc}
                          alt="Pairing QR code"
                          style={{
                            width: '100%',
                            height: '100%',
                            display: 'block',
                            objectFit: 'contain',
                          }}
                        />
                      </div>
                      {pairUrl && (
                        <a
                          href={pairUrl}
                          target="_blank"
                          rel="noreferrer noopener"
                          title="Open or copy pairing link"
                          style={{
                            fontSize: 10.5,
                            lineHeight: 1.35,
                            fontFamily: '"SF Mono", ui-monospace, monospace',
                            color: 'var(--accent)',
                            wordBreak: 'break-all',
                            textAlign: 'center',
                          }}
                        >
                          {pairUrl}
                        </a>
                      )}
                    </div>
                  )}
                  <div style={{ flex: 1, minWidth: 200 }}>
                    {pairing.code && (
                      <div style={{ marginBottom: 10 }}>
                        <div
                          style={{
                            fontSize: 11,
                            color: 'var(--text-muted)',
                            marginBottom: 2,
                          }}
                        >
                          Pairing Code
                        </div>
                        <div
                          style={{
                            fontSize: 26,
                            fontWeight: 700,
                            letterSpacing: '0.18em',
                            fontFamily: '"SF Mono", ui-monospace, monospace',
                          }}
                        >
                          {String(pairing.code)}
                        </div>
                      </div>
                    )}
                    {lanUrls.length > 0 && (
                      <div style={{ marginBottom: 10 }}>
                        <div
                          style={{
                            fontSize: 11,
                            color: 'var(--text-muted)',
                            marginBottom: 4,
                          }}
                        >
                          LAN URLs
                        </div>
                        {lanUrls.map((url) => (
                          <div
                            key={url}
                            style={{
                              fontSize: 12,
                              fontFamily: '"SF Mono", ui-monospace, monospace',
                              color: 'var(--text-secondary)',
                              wordBreak: 'break-all',
                            }}
                          >
                            {url}
                          </div>
                        ))}
                      </div>
                    )}
                    {pairing.expires_at && (
                      <div style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                        Expires: {String(pairing.expires_at)}
                      </div>
                    )}
                  </div>
                </div>
              )}

              {onPairComplete && (
                <div className="zf-field">
                  <label>Pair With a Code</label>
                  <div style={{ display: 'flex', gap: 8 }}>
                    <input
                      style={{ flex: 1, minWidth: 0 }}
                      inputMode="numeric"
                      maxLength={6}
                      value={manualPairCode}
                      onChange={(e) =>
                        setManualPairCode(e.target.value.replace(/\D/g, '').slice(0, 6))
                      }
                      placeholder="6-digit code…"
                    />
                    <button
                      type="button"
                      className="zf-btn primary"
                      disabled={manualPairCode.length !== 6}
                      onClick={() => {
                        void onPairComplete(manualPairCode);
                        setManualPairCode('');
                      }}
                    >
                      Pair
                    </button>
                  </div>
                </div>
              )}

              <div className="zf-field">
                <label>Local Device Token</label>
                <div style={{ display: 'flex', gap: 8 }}>
                  <input
                    style={{ flex: 1 }}
                    value={tokenInput}
                    onChange={(e) => setTokenInput(e.target.value)}
                    placeholder="Paste device token…"
                  />
                  <button className="zf-btn primary" onClick={saveDeviceToken}>
                    Save
                  </button>
                </div>
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
}

export default SettingsModal;
