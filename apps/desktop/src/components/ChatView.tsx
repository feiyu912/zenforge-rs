import { useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowDown,
  Bot as BotIcon,
  Brain,
  Camera,
  Check,
  ChevronDown,
  ChevronRight,
  Folder,
  GitBranch,
  Loader2,
  Menu,
  Minimize2,
  PanelRight,
  Send,
  Sparkles,
  Square,
  Terminal,
  Users,
  Wrench,
  X,
  Zap,
  Globe,
} from 'lucide-react';
import { Markdown } from './Markdown';
import { VoiceButton } from './VoiceButton';
import {
  enterControlMode,
  exitControlMode,
  onControlBarEvent,
  onVoiceHotkey,
  sendVoiceHud,
  type ControlBarEvent,
  type VoiceInputControl,
  type VoiceHudState,
} from '../voice';
import {
  ImageAttachmentStrip,
  ImageLightbox,
  ImageThumbRow,
  dragHasImages,
  fileToImageAttachment,
  imageFilesFromClipboard,
  imageFilesFromDrop,
  pendingToInput,
  type PendingImage,
} from './ImageAttachmentStrip';
import { SlashCommandMenu, filterSlashItems, type SlashMenuItem } from './SlashCommandMenu';
import { extractLocalPreviewUrls } from './PreviewPane';
import { displayHandle, liveStatusLabel, liveStatusOf } from './botUtils';
import {
  api,
  effortLabel,
  modelProfileLabel,
  withApiPrefix,
  type BotInfo,
  type ComputerSessionStatus,
  type ContextBreakdown,
  type HistoryEvent,
  type HistoryToolStep,
  type HistoryTurn,
  type HistoryUsage,
  type ImageInput,
  type LiveRunState,
  type ModelConfig,
  type ModelProfile,
  type RunSummary,
  type SkillInfo,
  type TurnImageMeta,
  type WorkItem,
} from '../api';

export type SandboxMode = 'default' | 'read-only' | 'workspace-write' | 'full-access';

/** Info surfaced when the user clicks a subagent card to inspect it. */
export interface InspectAgentInfo {
  runId?: string;
  role: string;
  title?: string;
  prompt?: string;
  output?: string;
}

interface Props {
  runs: RunSummary[];
  activeRunId: string | null;
  history: HistoryEvent | null;
  historyLoading?: boolean;
  liveState: LiveRunState;
  lastTokensPerSec?: number | null;
  isStreaming: boolean;
  onSubmit: (prompt: string, images?: ImageInput[], optimisticImages?: TurnImageMeta[]) => void;
  onStop: () => void;
  onHistoryUpdated?: (history: HistoryEvent) => void;
  onNewConversation: () => void;
  onOpenSettings: () => void;
  onManageModels?: () => void;
  onClear: () => void;
  activeWorkspace: string;
  gitBranch?: string | null;
  modelConfig: ModelConfig | null;
  onModelConfigChange: (cfg: ModelConfig) => void;
  sandboxMode: SandboxMode;
  onSandboxModeChange: (mode: SandboxMode) => void;
  rightOpen: boolean;
  onToggleRight: () => void;
  pendingApprovals: number;
  /** Opens the conversation drawer on mobile (`< 768px`). */
  onOpenMobileMenu?: () => void;
  /** Opens the Right Panel straight to an agent's full transcript. */
  onInspectAgent?: (info: InspectAgentInfo) => void;
  /** Opens the Right Panel straight to the Desktop tab. */
  onInspectDesktop?: () => void;
  /** Called when the user asks to turn the active run into a bot routine. */
  onSaveAsBot?: () => void;
  savingAsBot?: boolean;
  /** Opens the Right Panel's Preview tab at a detected local URL. */
  onOpenPreview?: (url: string) => void;
  /** Installed skills surfaced as `/<name>` slash commands. */
  skills?: SkillInfo[];
  /** Skydive-style floating desktop Control Mode. */
  controlMode?: boolean;
  onControlModeChange?: (next: boolean) => void;
}

const REASONING_LEVELS = ['off', 'auto', 'low', 'medium', 'high', 'xhigh', 'max'] as const;
const SANDBOX_MODES: SandboxMode[] = ['default', 'read-only', 'workspace-write', 'full-access'];
const WEB_STEP_NAMES = new Set(['web_search', 'web_fetch', 'web_batch_fetch', 'web_find']);

const spinStyle = { animation: 'zf-spin 1s linear infinite' } as const;

const SUGGESTIONS = [
  'Explain this codebase and its architecture',
  'Fix the failing tests and summarize the changes',
  'Draft a small CLI tool with tests and docs',
  'Review recent changes for bugs and regressions',
];

function basename(path?: string | null): string {
  if (!path) return '';
  const cleaned = path.replace(/[\\/]+$/, '');
  const parts = cleaned.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? path;
}

/** Compact token count: `1M`, `2M`, `18.2k`, `4.5k`, `950`. */
function formatTokens(tokens: number): string {
  if (!Number.isFinite(tokens)) return '0';
  if (tokens >= 1_000_000) {
    const m = tokens / 1_000_000;
    const text = m >= 100 ? m.toFixed(0) : m.toFixed(1);
    return `${text.replace(/\.0$/, '')}M`;
  }
  if (tokens >= 1000) {
    const k = tokens / 1000;
    const text = k >= 100 ? k.toFixed(0) : k.toFixed(1);
    return `${text.replace(/\.0$/, '')}k`;
  }
  return Math.round(tokens).toLocaleString();
}

/** Context-window share of a single bucket: `0%`, `<1%`, `1%`, `26%`. */
function formatPercent(part: number, limit: number): string {
  if (!Number.isFinite(part) || part <= 0) return '0%';
  if (!Number.isFinite(limit) || limit <= 0) return '<1%';
  const pct = (part / limit) * 100;
  if (pct < 1) return '<1%';
  return `${Math.round(pct)}%`;
}

/** Context-window percentage used by the pill & popover header. */
function contextPercent(used: number, limit: number): string {
  if (!Number.isFinite(used) || used <= 0) return '0%';
  if (!Number.isFinite(limit) || limit <= 0) return '<1%';
  const pct = (used / limit) * 100;
  if (pct < 1) return '<1%';
  return `${Math.min(100, Math.round(pct))}%`;
}

/** Width of a horizontal context bar segment as a share of the full window. */
function contextBarWidth(tokens: number, limit: number): string {
  if (!Number.isFinite(tokens) || tokens <= 0) return '0%';
  if (!Number.isFinite(limit) || limit <= 0) return '0%';
  return `${Math.min(100, Math.max(0, (tokens / limit) * 100))}%`;
}

const CONTEXT_SEGMENTS: Array<{
  key: keyof Pick<ContextBreakdown, 'system_prompt_tokens' | 'system_tools_tokens' | 'skills_tokens' | 'messages_tokens'>;
  color: string;
}> = [
  // Dark dot = system prompt, deep green = system tools, sage = skills, light gray = messages.
  { key: 'system_prompt_tokens', color: '#2b2f2a' },
  { key: 'system_tools_tokens', color: '#2d6a4f' },
  { key: 'skills_tokens', color: '#7fa88b' },
  { key: 'messages_tokens', color: '#c7ccc2' },
];

function ContextWindowPill({
  context,
  usage,
  activeRunId,
  onCompacted,
}: {
  context: ContextBreakdown;
  usage?: HistoryUsage | null;
  activeRunId: string | null;
  onCompacted: (history: HistoryEvent | null) => void;
}) {
  const [open, setOpen] = useState(false);
  const [compacting, setCompacting] = useState(false);
  const [status, setStatus] = useState<string | null>(null);
  const wrapRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const onDown = (ev: MouseEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(ev.target as Node)) setOpen(false);
    };
    document.addEventListener('mousedown', onDown);
    return () => document.removeEventListener('mousedown', onDown);
  }, [open]);

  useEffect(() => {
    if (!status) return;
    const timer = window.setTimeout(() => setStatus(null), 4000);
    return () => window.clearTimeout(timer);
  }, [status]);

  const used = Math.max(0, context.used_tokens || 0);
  const limit = context.limit_tokens > 0 ? context.limit_tokens : 1;
  const pillPercent = contextPercent(used, limit);
  const usedWidth = contextBarWidth(used, limit);
  const cachedTokens = usage?.cached_tokens ?? 0;
  const inputTokens = usage?.input_tokens ?? 0;
  const cachePercent =
    cachedTokens > 0 && inputTokens > 0
      ? Math.round((cachedTokens / inputTokens) * 100)
      : null;

  const rows: Array<{ label: string; tokens: number; color: string }> = [
    { label: 'System prompt', tokens: context.system_prompt_tokens, color: CONTEXT_SEGMENTS[0].color },
    { label: 'System tools', tokens: context.system_tools_tokens, color: CONTEXT_SEGMENTS[1].color },
    { label: `Skills (${context.skills_count})`, tokens: context.skills_tokens, color: CONTEXT_SEGMENTS[2].color },
    { label: 'Messages', tokens: context.messages_tokens, color: CONTEXT_SEGMENTS[3].color },
  ];

  const compress = async () => {
    if (!activeRunId || compacting) return;
    setCompacting(true);
    setStatus(null);
    try {
      const result = await api.compactRun(activeRunId);
      if (result.compacted) {
        setStatus(
          `Compressed ${formatTokens(result.before_tokens)} → ${formatTokens(result.after_tokens)} tok`,
        );
        const nextHistory = await api.runHistory(activeRunId).catch(() => null);
        onCompacted(nextHistory);
      } else {
        setStatus(result.message ?? 'Context is already compact.');
      }
    } catch (err) {
      setStatus(err instanceof Error ? err.message : 'Compression failed');
    } finally {
      setCompacting(false);
    }
  };

  return (
    <div ref={wrapRef} style={{ position: 'relative', display: 'inline-flex' }}>
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        title="Context window"
        aria-label="Context window"
        style={{
          display: 'inline-flex',
          alignItems: 'center',
          gap: 6,
          padding: '4px 8px 4px 9px',
          borderRadius: 999,
          border: '1px solid var(--border-color)',
          background: 'var(--surface-bg)',
          fontSize: 12,
          color: 'var(--text-secondary)',
          cursor: 'pointer',
        }}
      >
        <span
          aria-hidden
          style={{
            display: 'inline-flex',
            width: 42,
            height: 5,
            borderRadius: 999,
            overflow: 'hidden',
            background: 'var(--border-color)',
          }}
        >
          <span
            style={{
              width: usedWidth,
              background: 'var(--accent)',
              borderRadius: 999,
            }}
          />
        </span>
        <span style={{ fontWeight: 600, fontVariantNumeric: 'tabular-nums' }}>{pillPercent}</span>
      </button>

      {open && (
        <div
          role="dialog"
          aria-label="Context window"
          style={{
            position: 'absolute',
            zIndex: 70,
            left: 0,
            bottom: 'calc(100% + 8px)',
            width: 300,
            padding: 14,
            borderRadius: 14,
            border: '1px solid var(--border-color)',
            background: 'var(--canvas-bg)',
            boxShadow: 'var(--shadow-pop)',
            display: 'flex',
            flexDirection: 'column',
            gap: 10,
          }}
        >
          <div style={{ display: 'flex', alignItems: 'baseline', justifyContent: 'space-between' }}>
            <span style={{ fontSize: 13, fontWeight: 650, color: 'var(--text-primary)' }}>Context window</span>
            <span style={{ fontSize: 13, fontWeight: 600, color: 'var(--text-secondary)' }}>{pillPercent}</span>
          </div>
          <div style={{ fontSize: 11.5, lineHeight: 1.45, color: 'var(--text-muted)' }}>
            Shows how much context this task uses; compression summarizes earlier messages.
          </div>

          <div
            aria-hidden
            style={{
              display: 'flex',
              width: '100%',
              height: 8,
              borderRadius: 999,
              overflow: 'hidden',
              background: 'var(--surface-bg)',
            }}
          >
            {CONTEXT_SEGMENTS.map((segment) => {
              const value = context[segment.key];
              if (value <= 0) return null;
              return (
                <span
                  key={segment.key}
                  style={{
                    width: contextBarWidth(value, limit),
                    background: segment.color,
                  }}
                />
              );
            })}
          </div>

          <div style={{ display: 'flex', flexDirection: 'column', gap: 7 }}>
            {rows.map((row) => (
              <div
                key={row.label}
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: 8,
                  fontSize: 12,
                  color: 'var(--text-secondary)',
                }}
              >
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 7, minWidth: 0 }}>
                  <span
                    style={{
                      width: 8,
                      height: 8,
                      borderRadius: '50%',
                      background: row.color,
                      flexShrink: 0,
                    }}
                  />
                  <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                    {row.label}
                  </span>
                </span>
                <span
                  style={{
                    display: 'inline-flex',
                    alignItems: 'baseline',
                    gap: 5,
                    color: 'var(--text-secondary)',
                    fontVariantNumeric: 'tabular-nums',
                    whiteSpace: 'nowrap',
                  }}
                >
                  <span>{formatPercent(row.tokens, limit)}</span>
                  <span style={{ color: 'var(--text-muted)' }}>({formatTokens(row.tokens)})</span>
                </span>
              </div>
            ))}
          </div>

          <div style={{ display: 'flex', alignItems: 'center', gap: 6, fontSize: 11.5, color: 'var(--text-muted)' }}>
            <span>
              {formatTokens(used)} / {formatTokens(limit)} tokens used
            </span>
            {cachePercent !== null && (
              <span
                title="Prompt cache hit rate"
                style={{
                  padding: '1px 7px',
                  borderRadius: 999,
                  border: '1px solid var(--border-color)',
                  background: 'var(--surface-bg)',
                  color: 'var(--text-secondary)',
                  fontSize: 10.5,
                  fontWeight: 600,
                  fontVariantNumeric: 'tabular-nums',
                  whiteSpace: 'nowrap',
                }}
              >
                Cache {cachePercent}%
              </span>
            )}
          </div>

          <button
            type="button"
            onClick={() => void compress()}
            disabled={!activeRunId || compacting}
            style={{
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'center',
              gap: 7,
              width: '100%',
              padding: '7px 10px',
              borderRadius: 10,
              border: 'none',
              background: 'var(--accent)',
              color: 'var(--accent-contrast)',
              fontSize: 12.5,
              fontWeight: 600,
              cursor: !activeRunId || compacting ? 'default' : 'pointer',
              opacity: !activeRunId || compacting ? 0.55 : 1,
            }}
          >
            {compacting ? <Loader2 size={13} style={spinStyle} /> : <Minimize2 size={13} />}
            {compacting ? 'Compressing…' : 'Compress context'}
          </button>

          {status && (
            <div style={{ fontSize: 11.5, color: 'var(--text-secondary)', textAlign: 'center' }}>{status}</div>
          )}
        </div>
      )}
    </div>
  );
}

function SpeedBadge({
  liveState,
  lastTokensPerSec,
}: {
  liveState: LiveRunState;
  lastTokensPerSec?: number | null;
}) {
  const validState =
    liveState.tokensPerSec != null &&
    Number.isFinite(liveState.tokensPerSec) &&
    liveState.tokensPerSec > 0
      ? liveState.tokensPerSec
      : null;
  const validLast =
    lastTokensPerSec != null && Number.isFinite(lastTokensPerSec) && lastTokensPerSec > 0
      ? lastTokensPerSec
      : null;
  const speed = validState ?? validLast;
  if (speed == null) return null;
  const label = speed >= 100 ? speed.toFixed(0) : speed.toFixed(1);
  const fromLive = validState != null;
  return (
    <span
      title={fromLive ? 'Output speed' : 'Output speed (last turn)'}
      style={{
        display: 'inline-flex',
        alignItems: 'center',
        gap: 5,
        padding: '4px 9px',
        borderRadius: 999,
        border: '1px solid var(--border-color)',
        background: 'var(--surface-bg)',
        fontSize: 12,
        color: 'var(--text-secondary)',
        fontVariantNumeric: 'tabular-nums',
        whiteSpace: 'nowrap',
      }}
    >
      <Zap size={12} color="var(--accent)" />
      <span style={{ fontWeight: 600 }}>{label}</span>
      <span style={{ color: 'var(--text-muted)' }}>tok/s</span>
    </span>
  );
}

function isDiffText(text: string): boolean {
  return /^(?:\+\+\+|---|@@|\+[^+]|-[^-])/m.test(text);
}

function DiffLines({ text }: { text: string }) {
  const lines = text.replace(/\r\n?/g, '\n').split('\n');
  return (
    <div className="zf-diff">
      {lines.map((line, i) => {
        const cls =
          line.startsWith('@@') || line.startsWith('+++') || line.startsWith('---')
            ? 'hunk'
            : line.startsWith('+')
              ? 'add'
              : line.startsWith('-')
                ? 'del'
                : '';
        return (
          <span key={i} className={`zf-diff-line${cls ? ` ${cls}` : ''}`}>
            {line || ' '}
          </span>
        );
      })}
    </div>
  );
}

function ArtifactImages({ text }: { text: string }) {
  const matches = Array.from(text.matchAll(/\/artifacts\/[A-Za-z0-9._-]+/g)).map((m) =>
    withApiPrefix(m[0]),
  );
  const unique = Array.from(new Set(matches));
  if (unique.length === 0) return null;
  return (
    <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8, marginTop: 6 }}>
      {unique.map((src) => (
        <a key={src} href={src} target="_blank" rel="noreferrer noopener">
          <img
            src={src}
            alt={basename(src)}
            style={{
              maxWidth: 240,
              maxHeight: 180,
              borderRadius: 9,
              border: '1px solid var(--border-color)',
              background: 'var(--surface-bg)',
              objectFit: 'contain',
              display: 'block',
            }}
          />
        </a>
      ))}
    </div>
  );
}

type NormalizedStatus = 'done' | 'error' | 'running';

function normalizeStatus(status?: string | null): NormalizedStatus {
  const raw = (status ?? '').toLowerCase();
  if (raw === 'running' || raw === 'pending' || raw === 'in_progress' || raw === 'queued') {
    return 'running';
  }
  if (
    raw === 'error' ||
    raw === 'failed' ||
    raw === 'cancelled' ||
    raw === 'canceled' ||
    raw === 'skipped'
  ) {
    return 'error';
  }
  return 'done';
}

function StatusBadge({ status }: { status: NormalizedStatus }) {
  return (
    <span className={`zf-card-status ${status}`}>
      {status === 'running' ? (
        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}>
          <Loader2 size={11} style={spinStyle} />
          running
        </span>
      ) : status === 'error' ? (
        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}>
          <X size={11} />
          error
        </span>
      ) : (
        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}>
          <Check size={11} />
          done
        </span>
      )}
    </span>
  );
}

type JsonRecord = Record<string, unknown>;

function isRecord(value: unknown): value is JsonRecord {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/** Parses a tool's `args` when it arrives as a JSON object or JSON string. */
function parseArgs(args: unknown): JsonRecord | null {
  if (isRecord(args)) return args;
  if (typeof args === 'string') {
    try {
      const parsed: unknown = JSON.parse(args);
      return isRecord(parsed) ? parsed : null;
    } catch {
      return null;
    }
  }
  return null;
}

function asText(value: unknown): string {
  if (value === undefined || value === null) return '';
  return typeof value === 'string' ? value : String(value);
}

function formatArgsText(args: unknown): string {
  if (args === undefined || args === null) return '';
  if (typeof args === 'string') return args;
  try {
    return JSON.stringify(args, null, 2);
  } catch {
    return String(args);
  }
}

function truncate(text: string, max: number): string {
  if (text.length <= max) return text;
  return `${text.slice(0, max - 1).trimEnd()}…`;
}

function formatDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return '';
  if (ms < 1000) return `${Math.round(ms)}ms`;
  return `${(ms / 1000).toFixed(1)}s`;
}

function ToolIcon({ name }: { name: string }) {
  const lower = name.toLowerCase();
  if (lower.includes('shell') || lower.includes('bash') || lower.includes('exec') || lower.includes('command')) {
    return <Terminal size={14} color="var(--text-muted)" />;
  }
  return <Wrench size={14} color="var(--text-muted)" />;
}

/** Chip + `@handle` describing which bot a `call_bot` handoff targeted. */
function BotHandoffIdentity({ args }: { args: unknown }) {
  const parsed = parseArgs(args);
  const raw = parsed
    ? asText(parsed.bot ?? parsed.handle ?? parsed.bot_id ?? parsed.target).trim()
    : '';
  const handle = raw ? (raw.startsWith('@') ? raw : `@${raw}`) : '';
  return (
    <>
      <span className="zf-kind-pill handoff">BOT HANDOFF</span>
      {handle && (
        <span className="zf-role-tag" title={handle}>
          · {handle}
        </span>
      )}
    </>
  );
}

/** Whether `name` is the `call_bot` handoff tool. */
function isCallBotTool(name: string): boolean {
  return name.toLowerCase().replace(/^[a-z0-9_-]+\./, '') === 'call_bot';
}

/** Chip + role label describing which subagent a `task` call dispatched. */
function SubagentIdentity({ args }: { args: unknown }) {
  const parsed = parseArgs(args);
  const spec = parsed ? asText(parsed.spec).trim() : '';
  const role = parsed ? asText(parsed.role).trim() : '';
  const label = spec || role;
  return (
    <>
      <span className="zf-kind-pill subagent">SUBAGENT</span>
      {label && (
        <span className="zf-role-tag" title={label}>
          · {label}
        </span>
      )}
    </>
  );
}

function subagentSummary(args: unknown): string {
  const parsed = parseArgs(args);
  if (!parsed) return '';
  return truncate(asText(parsed.task ?? parsed.prompt ?? parsed.spec ?? parsed.role).replace(/\s+/g, ' ').trim(), 120);
}

/** Extracts the persistent child run id a `task` card's result carries. */
function subagentRunIdFromOutput(output: string): string | undefined {
  const match = output.match(/subagent_run_id=([^\s]+)/);
  return match ? match[1] : undefined;
}

function SubagentCard({
  name,
  args,
  output,
  status,
  onInspectAgent,
}: {
  name: string;
  args: unknown;
  output?: string;
  status: NormalizedStatus;
  onInspectAgent?: (info: InspectAgentInfo) => void;
}) {
  const [open, setOpen] = useState(false);
  const outputText = output ?? '';
  const argsText = useMemo(() => formatArgsText(args), [args]);
  const parsed = useMemo(() => parseArgs(args), [args]);
  const taskPrompt = parsed ? asText(parsed.task ?? parsed.prompt).trim() : '';
  const role = parsed ? asText(parsed.spec ?? parsed.role).trim() || name : name;
  const childRunId = subagentRunIdFromOutput(outputText);
  const summaryText =
    subagentSummary(args) || truncate(outputText.replace(/\s+/g, ' ').trim(), 120);
  const showCollapsedSummary = !open && Boolean(summaryText);

  const inspect = () => {
    onInspectAgent?.({
      runId: childRunId,
      role,
      title: taskPrompt || role,
      prompt: taskPrompt || undefined,
      output: outputText || undefined,
    });
  };

  return (
    <div className="zf-card zf-subagent-card">
      <div style={{ display: 'flex', alignItems: 'stretch' }}>
        <button
          type="button"
          className="zf-card-head"
          style={{ flex: 1, minWidth: 0 }}
          onClick={() => {
            setOpen((v) => !v);
            if (onInspectAgent) inspect();
          }}
        >
          {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
          <Sparkles size={14} color="#6366f1" />
          <span className="zf-card-title" title={name}>
            {name}
          </span>
          <SubagentIdentity args={args} />
          <StatusBadge status={status} />
        </button>
        {onInspectAgent && (
          <button
            type="button"
            className="zf-icon-btn"
            onClick={inspect}
            title="Inspect subagent transcript"
            aria-label="Inspect subagent transcript"
            style={{ flexShrink: 0, alignSelf: 'center', marginRight: 6 }}
          >
            <PanelRight size={14} />
          </button>
        )}
      </div>
      {showCollapsedSummary && <div className="zf-card-summary">{summaryText}</div>}
      {open && (
        <div className="zf-card-body">
          {taskPrompt && (
            <div style={{ marginBottom: outputText ? 10 : 0 }}>
              <div style={{ color: 'var(--text-muted)', fontSize: 11, marginBottom: 3 }}>PROMPT</div>
              <pre style={{ margin: 0, whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>
                {taskPrompt}
              </pre>
            </div>
          )}
          {!taskPrompt && argsText && (
            <div style={{ marginBottom: outputText ? 10 : 0 }}>
              <div style={{ color: 'var(--text-muted)', fontSize: 11, marginBottom: 3 }}>ARGS</div>
              <pre style={{ margin: 0, whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>
                {argsText}
              </pre>
            </div>
          )}
          {outputText && (
            <div>
              <div style={{ color: 'var(--text-muted)', fontSize: 11, marginBottom: 3 }}>RESULT</div>
              {isDiffText(outputText) ? (
                <DiffLines text={outputText} />
              ) : (
                <pre style={{ margin: 0, whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>
                  {outputText}
                </pre>
              )}
              <ArtifactImages text={outputText} />
            </div>
          )}
          {onInspectAgent && (
            <div style={{ marginTop: 8 }}>
              <button type="button" className="zf-btn" onClick={inspect} style={{ fontSize: 11.5, padding: '4px 9px' }}>
                <PanelRight size={12} />
                Open in Right Panel
              </button>
            </div>
          )}
        </div>
      )}
    </div>
  );
}

function NodeStatusGlyph({ status }: { status: string }) {
  const normalized = normalizeStatus(status);
  if (normalized === 'running') return <Loader2 size={12} style={spinStyle} />;
  if (normalized === 'error') return <span>✕</span>;
  return <span>✓</span>;
}

/** One node row in the Team DAG: role, status glyph, duration, summary. */
function DagNode({
  node,
  onInspectAgent,
}: {
  node: JsonRecord;
  onInspectAgent?: (info: InspectAgentInfo) => void;
}) {
  const role = asText(node.role ?? node.task_id ?? node.id) || 'task';
  const status = asText(node.status) || 'done';
  const normalized = normalizeStatus(status);
  const duration = typeof node.duration_ms === 'number' ? formatDuration(node.duration_ms) : '';
  const summary = truncate(
    asText(node.summary ?? node.error ?? node.output).replace(/\s+/g, ' ').trim(),
    120,
  );
  const dependsOn = Array.isArray(node.depends_on)
    ? node.depends_on.map(asText).filter(Boolean)
    : [];
  const tooltip = [status, summary].filter(Boolean).join(' · ');
  const runId = asText(node.run_id).trim() || undefined;
  const prompt = asText(node.prompt).trim() || undefined;
  const row = (
    <>
      <span className={`zf-dag-status ${normalized}`}>
        <NodeStatusGlyph status={status} />
      </span>
      <span className="zf-dag-role">{role}</span>
      {dependsOn.length > 0 && (
        <span className="zf-dag-node dep" title={`Depends on ${dependsOn.join(', ')}`}>
          after {dependsOn.join(', ')}
        </span>
      )}
      {!summary && <span className="zf-dag-summary" />}
      <span className="zf-dag-summary">{summary}</span>
      {duration && <span className="zf-dag-duration">{duration}</span>}
    </>
  );
  if (!onInspectAgent) {
    return (
      <div className={`zf-dag-node ${normalized}`} title={tooltip || undefined}>
        {row}
      </div>
    );
  }
  return (
    <button
      type="button"
      className={`zf-dag-node ${normalized}`}
      title={tooltip ? `${tooltip} · click to inspect` : 'Inspect agent'}
      style={{ width: '100%', textAlign: 'left', cursor: 'pointer' }}
      onClick={() =>
        onInspectAgent({
          runId,
          role,
          title: role,
          prompt,
          output: asText(node.summary ?? node.error ?? node.output) || undefined,
        })
      }
    >
      {row}
    </button>
  );
}

/** Collapsed summary of a Team DAG: registered tasks with their status. */
function DagCollapsedSummary({ tasks }: { tasks: JsonRecord[] }) {
  if (tasks.length === 0) return null;
  return (
    <div className="zf-dag-node rollup">
      {tasks.map((task, i) => {
        const role = asText(task.role) || asText(task.id) || `task ${i + 1}`;
        const status = normalizeStatus(asText(task.status));
        const glyph = status === 'error' ? '✕' : status === 'running' ? '…' : '✓';
        return (
          <span
            key={`${asText(task.id) || role}-${i}`}
            style={{
              display: 'inline-flex',
              alignItems: 'center',
              gap: 4,
              marginRight: i < tasks.length - 1 ? 10 : 0,
            }}
          >
            <span className={`zf-dag-status ${status}`} style={{ width: 10 }}>
              {glyph}
            </span>
            <span>{role}</span>
          </span>
        );
      })}
    </div>
  );
}

function TeamCard({
  name,
  args,
  output,
  status,
  onInspectAgent,
}: {
  name: string;
  args: unknown;
  output?: string;
  status: NormalizedStatus;
  onInspectAgent?: (info: InspectAgentInfo) => void;
}) {
  const [open, setOpen] = useState(false);
  const outputText = output ?? '';

  const parsedArgs = useMemo(() => parseArgs(args), [args]);
  const parsedOutput = useMemo(() => {
    if (!outputText.trim()) return null;
    try {
      const value: unknown = JSON.parse(outputText);
      return isRecord(value) ? value : null;
    } catch {
      return null;
    }
  }, [outputText]);

  const argTasks = useMemo<JsonRecord[]>(() => {
    if (!parsedArgs) return [];
    const raw = parsedArgs.tasks;
    if (Array.isArray(raw)) return raw.filter(isRecord);
    if (isRecord(raw)) {
      return Object.entries(raw).map<JsonRecord>(([id, value]) =>
        isRecord(value) ? { id, ...value } : { id, role: asText(value) },
      );
    }
    return [];
  }, [parsedArgs]);

  const resultNodes = useMemo<JsonRecord[]>(() => {
    if (!parsedOutput) return [];
    const raw = parsedOutput.results ?? parsedOutput.tasks ?? parsedOutput.nodes;
    if (Array.isArray(raw)) return raw.filter(isRecord);
    if (isRecord(raw)) {
      return Object.entries(raw).map<JsonRecord>(([taskId, value]) =>
        isRecord(value) ? { task_id: taskId, ...value } : { task_id: taskId },
      );
    }
    return [];
  }, [parsedOutput]);

  const tasks = resultNodes.length > 0 ? resultNodes : argTasks;
  const agentCount = resultNodes.length || argTasks.length;
  const teamId = parsedArgs ? asText(parsedArgs.team_id).trim() : '';

  const parsedOutputMeta = useMemo(() => {
    if (!parsedOutput) return null;
    const {
      results: _results,
      tasks: _tasks,
      nodes: _nodes,
      team_id: _teamId,
      ...rest
    } = parsedOutput;
    return {
      restText: Object.keys(rest).length > 0 ? JSON.stringify(rest, null, 2) : '',
      isStructured: true,
    };
  }, [parsedOutput]);

  let body: React.ReactNode;
  if (tasks.length > 0) {
    body = tasks.map((node, i) => (
      <DagNode
        key={`${asText(node.task_id ?? node.id) || asText(node.role) || i}-${i}`}
        node={node}
        onInspectAgent={onInspectAgent}
      />
    ));
  } else if (!outputText.trim()) {
    body = <div className="zf-dag-node rollup">No tasks reported yet…</div>;
  } else if (parsedOutput) {
    body = parsedOutputMeta?.restText ? (
      <pre style={{ margin: 0, whiteSpace: 'pre-wrap', overflowWrap: 'anywhere', fontSize: 11.5 }}>
        {parsedOutputMeta.restText}
      </pre>
    ) : (
      <div className="zf-dag-node rollup">No task results in output.</div>
    );
  } else {
    // Non-JSON output (e.g. a streamed fragment or tool-level error): show it verbatim.
    body = (
      <pre style={{ margin: 0, whiteSpace: 'pre-wrap', overflowWrap: 'anywhere', fontSize: 11.5 }}>
        {outputText}
      </pre>
    );
  }

  const showCollapsedSummary = !open && argTasks.length > 0 && resultNodes.length === 0;

  return (
    <div className="zf-card zf-team-card">
      <button type="button" className="zf-card-head" onClick={() => setOpen((v) => !v)}>
        {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
        <Users size={14} color="#14b8a6" />
        <span className="zf-card-title" title={name}>
          {name}
        </span>
        <span className="zf-kind-pill team">TEAM DAG</span>
        {teamId && <span className="zf-role-tag">· {teamId}</span>}
        {agentCount > 0 && (
          <span className="zf-role-tag" style={{ color: 'var(--text-muted)', fontWeight: 500 }}>
            · {agentCount} {agentCount === 1 ? 'agent' : 'agents'}
          </span>
        )}
        <StatusBadge status={status} />
      </button>
      {!open && showCollapsedSummary && <DagCollapsedSummary tasks={argTasks} />}
      {open && <div className="zf-dag-body">{body}</div>}
    </div>
  );
}

function ToolCard({
  item,
  onInspectAgent,
  onInspectDesktop,
  onOpenPreview,
}: {
  item: WorkItem;
  onInspectAgent?: (info: InspectAgentInfo) => void;
  onInspectDesktop?: () => void;
  onOpenPreview?: (url: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const output = item.output ?? '';
  const hasDiff = isDiffText(output);
  const kind = toolCardKind(item.name);
  const previewUrls = useMemo(() => extractLocalPreviewUrls(toolOutputText(item)), [item.name, item.args, item.output]);
  const desktop = isDesktopTool(item.name);
  const argsText = useMemo(() => {
    if (item.args === undefined || item.args === null) return '';
    if (typeof item.args === 'string') return item.args;
    try {
      return JSON.stringify(item.args, null, 2);
    } catch {
      return String(item.args);
    }
  }, [item.args]);

  if (kind === 'task') {
    return (
      <SubagentCard
        name={item.name}
        args={item.args}
        output={output}
        status={normalizeStatus(item.status)}
        onInspectAgent={onInspectAgent}
      />
    );
  }
  if (kind === 'team') {
    return (
      <TeamCard
        name={item.name}
        args={item.args}
        output={output}
        status={normalizeStatus(item.status)}
        onInspectAgent={onInspectAgent}
      />
    );
  }

  return (
    <div className="zf-card">
      <div style={{ display: 'flex', alignItems: 'stretch' }}>
        <button
          type="button"
          className="zf-card-head"
          style={{ flex: 1, minWidth: 0 }}
          onClick={() => {
            setOpen((v) => !v);
            if (desktop && onInspectDesktop) onInspectDesktop();
          }}
        >
          {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
          <ToolIcon name={item.name} />
          <span className="zf-card-title">{item.name}</span>
          {isCallBotTool(item.name) && <BotHandoffIdentity args={item.args} />}
          <StatusBadge status={normalizeStatus(item.status)} />
        </button>
        {desktop && onInspectDesktop && (
          <button
            type="button"
            className="zf-icon-btn"
            onClick={() => onInspectDesktop()}
            title="Open Desktop panel"
            aria-label="Open Desktop panel"
            style={{ flexShrink: 0, alignSelf: 'center', marginRight: 6 }}
          >
            <PanelRight size={14} />
          </button>
        )}
      </div>
      {open && (
        <div className="zf-card-body">
          {argsText && (
            <div style={{ marginBottom: output ? 10 : 0 }}>
              <div style={{ color: 'var(--text-muted)', fontSize: 11, marginBottom: 3 }}>ARGS</div>
              <pre style={{ margin: 0, whiteSpace: 'pre-wrap' }}>{argsText}</pre>
            </div>
          )}
          {output && (
            <div>
              <div style={{ color: 'var(--text-muted)', fontSize: 11, marginBottom: 3 }}>OUTPUT</div>
              {hasDiff ? (
                <DiffLines text={output} />
              ) : (
                <pre style={{ margin: 0, whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>{output}</pre>
              )}
              <ArtifactImages text={output} />
            </div>
          )}
        </div>
      )}
      {previewUrls.length > 0 && (
        <div style={{ padding: '0 10px 8px' }}>
          <PreviewPill urls={previewUrls} onOpenPreview={onOpenPreview} />
        </div>
      )}
    </div>
  );
}

/** Inline pill that opens a detected local dev-server URL in the right Preview tab. */
function PreviewPill({
  urls,
  onOpenPreview,
}: {
  urls: string[];
  onOpenPreview?: (url: string) => void;
}) {
  if (!onOpenPreview || urls.length === 0) return null;
  return (
    <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6, marginTop: 6 }}>
      {urls.map((url) => (
        <button
          key={url}
          type="button"
          onClick={() => onOpenPreview(url)}
          title={`Open preview: ${url}`}
          style={{
            display: 'inline-flex',
            alignItems: 'center',
            gap: 6,
            padding: '4px 10px',
            borderRadius: 999,
            border: '1px solid var(--border-color)',
            background: 'var(--accent-soft)',
            color: 'var(--accent)',
            fontSize: 12,
            fontWeight: 600,
            cursor: 'pointer',
          }}
        >
          <Globe size={12} />
          Preview {url.replace(/^https?:\/\//, '').replace(/\/$/, '')}
        </button>
      ))}
    </div>
  );
}

/** Text of a tool call's args+output that may mention a local server URL. */
function toolOutputText(item: { name: string; args?: unknown; output?: string | null }): string {
  const lower = item.name.toLowerCase();
  const isShell =
    lower.includes('shell') || lower.includes('bash') || lower.includes('exec') || lower.includes('command');
  if (!isShell) return '';
  return `${typeof item.args === 'string' ? item.args : JSON.stringify(item.args ?? '')} ${item.output ?? ''}`;
}

function toolCardKind(name: string): 'task' | 'team' | 'plain' {
  const normalized = name.toLowerCase().replace(/^[a-z0-9_-]+\./, '');
  if (normalized === 'team_run') return 'team';
  if (normalized === 'task' || normalized === 'subagent') return 'task';
  return 'plain';
}

/** Whether `name` is one of the desktop computer-use tools: clicking its
 * card opens the Right Panel's Desktop tab. */
function isDesktopTool(name: string): boolean {
  const normalized = name.toLowerCase().replace(/^[a-z0-9_-]+\./, '');
  return (
    normalized === 'desktop_screenshot' ||
    normalized === 'desktop_ax_tree' ||
    normalized === 'desktop_background_action' ||
    normalized === 'desktop_vla_task' ||
    normalized === 'desktop_session_task' ||
    normalized === 'desktop_action'
  );
}

function ThinkingBlock({ text, active }: { text: string; active: boolean }) {
  const [open, setOpen] = useState(false);
  if (!text) return null;
  return (
    <div style={{ marginBottom: 8 }}>
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        style={{
          display: 'inline-flex',
          alignItems: 'center',
          gap: 7,
          padding: '4px 9px',
          borderRadius: 999,
          border: '1px solid var(--border-color)',
          background: 'var(--surface-bg)',
          fontSize: 12,
          color: 'var(--text-secondary)',
        }}
      >
        {active ? (
          <span className="zf-thinking-dot" style={{ width: 7, height: 7 }} />
        ) : (
          <Brain size={13} />
        )}
        <span>{active ? 'Thinking…' : 'Thought for a moment'}</span>
        {open ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
      </button>
      {open && (
        <div
          className="zf-thinking-text"
          style={{
            marginTop: 6,
            padding: '8px 10px',
            borderRadius: 10,
            border: '1px solid var(--border-color)',
            background: 'var(--surface-bg)',
            color: 'var(--text-secondary)',
            fontSize: 12.5,
          }}
        >
          {text}
        </div>
      )}
    </div>
  );
}

function HistoryStepCard({
  step,
  onInspectAgent,
  onInspectDesktop,
  onOpenPreview,
}: {
  step: HistoryToolStep;
  onInspectAgent?: (info: InspectAgentInfo) => void;
  onInspectDesktop?: () => void;
  onOpenPreview?: (url: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const output = step.output ?? '';
  const hasDiff = isDiffText(output);
  const kind = toolCardKind(step.name);
  const desktop = isDesktopTool(step.name);
  const status: NormalizedStatus = step.is_error ? 'error' : 'done';
  const previewUrls = useMemo(
    () => extractLocalPreviewUrls(toolOutputText({ name: step.name, args: step.args, output: step.output })),
    [step.name, step.args, step.output],
  );
  const argsText = useMemo(() => {
    if (step.args === undefined || step.args === null) return '';
    if (typeof step.args === 'string') return step.args;
    try {
      return JSON.stringify(step.args, null, 2);
    } catch {
      return String(step.args);
    }
  }, [step.args]);

  if (kind === 'task') {
    return (
      <div style={{ marginBottom: 8 }}>
        <SubagentCard
          name={step.name}
          args={step.args}
          output={output}
          status={status}
          onInspectAgent={onInspectAgent}
        />
      </div>
    );
  }
  if (kind === 'team') {
    return (
      <div style={{ marginBottom: 8 }}>
        <TeamCard
          name={step.name}
          args={step.args}
          output={output}
          status={status}
          onInspectAgent={onInspectAgent}
        />
      </div>
    );
  }

  return (
    <div className="zf-card" style={{ marginBottom: 8 }}>
      <div style={{ display: 'flex', alignItems: 'stretch' }}>
        <button
          type="button"
          className="zf-card-head"
          style={{ flex: 1, minWidth: 0 }}
          onClick={() => {
            setOpen((v) => !v);
            if (desktop && onInspectDesktop) onInspectDesktop();
          }}
        >
          {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
          <ToolIcon name={step.name} />
          <span className="zf-card-title">{step.name}</span>
          {isCallBotTool(step.name) && <BotHandoffIdentity args={step.args} />}
          <StatusBadge status={status} />
        </button>
        {desktop && onInspectDesktop && (
          <button
            type="button"
            className="zf-icon-btn"
            onClick={() => onInspectDesktop()}
            title="Open Desktop panel"
            aria-label="Open Desktop panel"
            style={{ flexShrink: 0, alignSelf: 'center', marginRight: 6 }}
          >
            <PanelRight size={14} />
          </button>
        )}
      </div>
      {step.preamble && (
        <div
          style={{
            padding: '6px 12px 8px',
            fontSize: 12.5,
            color: 'var(--text-secondary)',
            whiteSpace: 'pre-wrap',
            overflowWrap: 'anywhere',
          }}
        >
          {step.preamble}
        </div>
      )}
      {open && (
        <div className="zf-card-body">
          {argsText && (
            <div style={{ marginBottom: output ? 10 : 0 }}>
              <div style={{ color: 'var(--text-muted)', fontSize: 11, marginBottom: 3 }}>ARGS</div>
              <pre style={{ margin: 0, whiteSpace: 'pre-wrap' }}>{argsText}</pre>
            </div>
          )}
          {output && (
            <div>
              <div style={{ color: 'var(--text-muted)', fontSize: 11, marginBottom: 3 }}>
                {step.is_error ? 'ERROR' : 'OUTPUT'}
              </div>
              {hasDiff ? (
                <DiffLines text={output} />
              ) : (
                <pre style={{ margin: 0, whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>
                  {output}
                </pre>
              )}
              <ArtifactImages text={output} />
            </div>
          )}
        </div>
      )}
      {previewUrls.length > 0 && (
        <div style={{ padding: '0 10px 8px' }}>
          <PreviewPill urls={previewUrls} onOpenPreview={onOpenPreview} />
        </div>
      )}
    </div>
  );
}

/** A run of consecutive web-search/fetch steps collapsed into one card. */
type StepTile<S> =
  | { kind: 'step'; step: S }
  | { kind: 'web-group'; steps: S[] };

function isWebStepName(name: string): boolean {
  const normalized = name.toLowerCase().replace(/^[a-z0-9_-]+\./, '');
  return WEB_STEP_NAMES.has(normalized);
}

function groupStepTiles<S extends { name: string }>(steps: S[]): StepTile<S>[] {
  const tiles: StepTile<S>[] = [];
  let group: S[] = [];
  const flush = () => {
    if (group.length > 0) {
      tiles.push({ kind: 'web-group', steps: group });
      group = [];
    }
  };
  for (const step of steps) {
    if (isWebStepName(step.name)) {
      group.push(step);
    } else {
      flush();
      tiles.push({ kind: 'step', step });
    }
  }
  flush();
  return tiles;
}

type WebStepStatus = 'running' | 'done' | 'error';

interface WebStepView {
  id: string;
  name: string;
  args: unknown;
  output?: string | null;
  status: WebStepStatus;
}

/** Total search queries across all `web_search` steps (incl. parallel `queries`). */
function countWebSearches(steps: WebStepView[]): number {
  let total = 0;
  for (const step of steps) {
    const normalized = step.name.toLowerCase().replace(/^[a-z0-9_-]+\./, '');
    if (normalized !== 'web_search') continue;
    const parsed = parseArgs(step.args);
    const queries = parsed?.queries;
    if (Array.isArray(queries)) {
      const nonEmpty = queries.filter((q) => asText(q).trim() !== '').length;
      total += nonEmpty;
      continue;
    }
    const single = parsed ? asText(parsed.query).trim() : '';
    total += single ? 1 : 0;
  }
  return total;
}

/** Total fetched URLs across all `web_fetch` / `web_batch_fetch` steps. */
function countWebFetches(steps: WebStepView[]): number {
  let total = 0;
  for (const step of steps) {
    const normalized = step.name.toLowerCase().replace(/^[a-z0-9_-]+\./, '');
    const parsed = parseArgs(step.args);
    if (normalized === 'web_batch_fetch') {
      const urls = parsed?.urls;
      if (Array.isArray(urls)) {
        total += urls.filter((u) => asText(u).trim() !== '').length;
      }
      continue;
    }
    if (normalized === 'web_fetch') {
      const target = parsed ? asText(parsed.url ?? parsed.uri ?? parsed.href).trim() : '';
      if (target) total += 1;
    }
  }
  return total;
}

/** Compact 1-line summary of a web group's search and fetch counts. */
function webGroupSummary(steps: WebStepView[]): string {
  const parts: string[] = [];
  const searches = countWebSearches(steps);
  const fetches = countWebFetches(steps);
  if (searches > 0) parts.push(`${searches} ${searches === 1 ? 'query' : 'queries'}`);
  if (fetches > 0) parts.push(`${fetches} ${fetches === 1 ? 'page' : 'pages'}`);
  if (parts.length === 0) {
    return `${steps.length} ${steps.length === 1 ? 'step' : 'steps'}`;
  }
  return parts.join(' · ');
}

/** Short human-readable hint for a web step: the query, or the target domain. */
function webStepPreview(step: { name: string; args: unknown }): string {
  const parsed = parseArgs(step.args);
  const query = parsed
    ? asText(parsed.query ?? parsed.q ?? parsed.pattern ?? parsed.text).trim()
    : asText(step.args).trim();
  if (query) return query;
  const target = parsed ? asText(parsed.url ?? parsed.uri ?? parsed.href).trim() : '';
  if (target) {
    try {
      return new URL(target).hostname;
    } catch {
      return target;
    }
  }
  return '';
}

/** Query/domain preview snippets, deduplicated in order and capped. */
function webGroupPreviews(steps: WebStepView[]): string[] {
  const seen = new Set<string>();
  const previews: string[] = [];
  for (const step of steps) {
    const raw = webStepPreview(step);
    const key = raw.toLowerCase();
    if (!raw || seen.has(key)) continue;
    seen.add(key);
    previews.push(raw);
    if (previews.length >= 3) break;
  }
  return previews;
}

function WebStepGroupCard({
  steps,
  onInspectAgent,
  onInspectDesktop,
  onOpenPreview,
}: {
  steps: WebStepView[];
  onInspectAgent?: (info: InspectAgentInfo) => void;
  onInspectDesktop?: () => void;
  onOpenPreview?: (url: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const running = steps.some((s) => s.status === 'running');
  const failed = steps.filter((s) => s.status === 'error').length;
  const succeeded = steps.length - failed;
  const allFailed = !running && steps.length > 0 && succeeded === 0;
  const previews = webGroupPreviews(steps);
  const previewText = previews.map((p) => truncate(p, 36)).join(' · ');
  const summary = webGroupSummary(steps);

  return (
    <div className={`zf-web-group${running ? ' is-running' : ''}`}>
      <button
        type="button"
        className="zf-web-group-head"
        onClick={() => setOpen((v) => !v)}
        title={
          previewText
            ? `${previewText}\nClick to ${open ? 'collapse' : 'expand'} web steps`
            : `Click to ${open ? 'collapse' : 'expand'} web steps`
        }
        aria-expanded={open}
      >
        <span className="zf-web-group-glyph" aria-hidden="true">
          {running ? <Loader2 size={13} style={spinStyle} /> : <Globe size={13} />}
        </span>
        <span className="zf-web-group-label">
          {running ? 'Searching the web' : 'Searched the web'}
          {running && <span className="zf-web-group-ellipsis" aria-hidden="true" />}
        </span>
        <span className="zf-web-group-count">· {summary}</span>
        {!running && allFailed && <span className="zf-web-group-note is-failed">· {failed} failed</span>}
        <span className="zf-web-group-chevron" aria-hidden="true">
          {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
        </span>
      </button>
      {open && (
        <div className="zf-web-group-list">
          {steps.map((step) => (
            <HistoryStepCard
              key={step.id}
              step={{
                id: step.id,
                name: step.name,
                args: step.args,
                output: step.output ?? '',
                is_error: step.status === 'error',
              }}
              onInspectAgent={onInspectAgent}
              onInspectDesktop={onInspectDesktop}
              onOpenPreview={onOpenPreview}
            />
          ))}
        </div>
      )}
    </div>
  );
}

function StreamingBody({
  liveState,
  onInspectAgent,
  onInspectDesktop,
  onOpenPreview,
}: {
  liveState: LiveRunState;
  onInspectAgent?: (info: InspectAgentInfo) => void;
  onInspectDesktop?: () => void;
  onOpenPreview?: (url: string) => void;
}) {
  const liveText = liveState.streamingText;
  const livePreviewUrls = useMemo(() => extractLocalPreviewUrls(liveText), [liveText]);
  const tiles = groupStepTiles(liveState.workItems);
  return (
    <>
      {liveState.thinking && <ThinkingBlock text={liveState.thinking} active={liveState.isThinking} />}
      {liveState.workItems.length > 0 && (
        <div className="zf-work">
          {tiles.map((tile) => {
            if (tile.kind === 'web-group') {
              const views: WebStepView[] = tile.steps.map((item) => ({
                id: item.id,
                name: item.name,
                args: item.args,
                output: item.output,
                status: item.status,
              }));
              return (
                <WebStepGroupCard
                  key={`web-${tile.steps[0]?.id ?? 'group'}`}
                  steps={views}
                  onInspectAgent={onInspectAgent}
                  onInspectDesktop={onInspectDesktop}
                  onOpenPreview={onOpenPreview}
                />
              );
            }
            return (
              <ToolCard
                key={tile.step.id}
                item={tile.step}
                onInspectAgent={onInspectAgent}
                onInspectDesktop={onInspectDesktop}
                onOpenPreview={onOpenPreview}
              />
            );
          })}
        </div>
      )}
      {liveText && <Markdown content={liveText} />}
      {livePreviewUrls.length > 0 && (
        <PreviewPill urls={livePreviewUrls} onOpenPreview={onOpenPreview} />
      )}
      {liveState.isThinking && !liveText && !liveState.thinking && (
        <div className="zf-thinking">
          <span className="zf-thinking-dot" />
          <span>Thinking…</span>
        </div>
      )}
    </>
  );
}

function HistoryTurnBlock({
  turn,
  liveState,
  streaming,
  onInspectAgent,
  onInspectDesktop,
  onOpenPreview,
}: {
  turn: HistoryTurn;
  liveState: LiveRunState;
  streaming: boolean;
  onInspectAgent?: (info: InspectAgentInfo) => void;
  onInspectDesktop?: () => void;
  onOpenPreview?: (url: string) => void;
}) {
  const steps = turn.steps ?? [];
  const tiles = useMemo(() => groupStepTiles(steps), [steps]);
  const answerPreviewUrls = useMemo(() => extractLocalPreviewUrls(turn.answer ?? ''), [turn.answer]);
  const hasLive =
    streaming &&
    (liveState.isThinking ||
      liveState.isStreaming ||
      Boolean(liveState.thinking) ||
      Boolean(liveState.streamingText) ||
      liveState.workItems.length > 0);
  const hasBody =
    Boolean(turn.thinking) ||
    steps.length > 0 ||
    Boolean(turn.answer) ||
    hasLive;
  if (!hasBody) return null;

  return (
    <div className="zf-msg">
      <div className="zf-msg-avatar">Z</div>
      <div className="zf-msg-body">
        {turn.thinking && (
          <ThinkingBlock text={turn.thinking} active={streaming && liveState.isThinking} />
        )}
        {steps.length > 0 && (
          <div className="zf-work">
            {tiles.map((tile) => {
              if (tile.kind === 'web-group') {
                const views: WebStepView[] = tile.steps.map((step, idx) => ({
                  id: step.id || `${step.name}-${idx}`,
                  name: step.name,
                  args: step.args,
                  output: step.output,
                  status: step.is_error ? 'error' : 'done',
                }));
                return (
                  <WebStepGroupCard
                    key={`web-${views[0]?.id ?? 'group'}`}
                    steps={views}
                    onInspectAgent={onInspectAgent}
                    onInspectDesktop={onInspectDesktop}
                    onOpenPreview={onOpenPreview}
                  />
                );
              }
              const step = tile.step;
              return (
                <HistoryStepCard
                  key={step.id || `${step.name}-${step.output ?? ''}`}
                  step={step}
                  onInspectAgent={onInspectAgent}
                  onInspectDesktop={onInspectDesktop}
                  onOpenPreview={onOpenPreview}
                />
              );
            })}
          </div>
        )}
        {hasLive && (
          <StreamingBody
            liveState={liveState}
            onInspectAgent={onInspectAgent}
            onInspectDesktop={onInspectDesktop}
            onOpenPreview={onOpenPreview}
          />
        )}
        {turn.answer && <Markdown content={turn.answer} />}
        {answerPreviewUrls.length > 0 && (
          <PreviewPill urls={answerPreviewUrls} onOpenPreview={onOpenPreview} />
        )}
      </div>
    </div>
  );
}

/** Red callout shown when a run ended in `RunFailed` (or the live stream reported
 * an error) and nothing is currently streaming — so failures are never silent. */
function RunErrorBanner({ message }: { message: string }) {
  return (
    <div
      role="alert"
      style={{
        marginTop: 12,
        padding: '9px 12px',
        borderRadius: 10,
        border: '1px solid var(--diff-del-text)',
        background: 'rgba(239, 68, 68, 0.08)',
        color: 'var(--diff-del-text)',
        fontSize: 12.5,
        fontWeight: 550,
        whiteSpace: 'pre-wrap',
        overflowWrap: 'anywhere',
      }}
    >
      Run failed: {message}
    </div>
  );
}

function Transcript({
  history,
  liveState,
  isStreaming,
  onInspectAgent,
  onInspectDesktop,
  onOpenPreview,
}: {
  history: HistoryEvent | null;
  liveState: LiveRunState;
  isStreaming: boolean;
  onInspectAgent?: (info: InspectAgentInfo) => void;
  onInspectDesktop?: () => void;
  onOpenPreview?: (url: string) => void;
}) {
  const [lightbox, setLightbox] = useState<{ src: string; alt?: string } | null>(null);
  const streaming = isStreaming || liveState.isStreaming;
  const errorText = liveState.error && !streaming ? liveState.error : null;
  const historyError = history?.error && !streaming ? history.error : null;
  const bannerError = errorText || historyError;

  const turns = useMemo<HistoryTurn[] | null>(() => {
    if (!history) return null;
    if (Array.isArray(history.turns) && history.turns.length > 0) return history.turns;
    return null;
  }, [history]);

  if (turns) {
    // A turn that has materialized from history already owns its content; the
    // live state only belongs to the last turn while that turn is still
    // streaming (or when no turn exists to fold it into).
    const liveHasContent =
      Boolean(liveState.thinking) ||
      Boolean(liveState.streamingText) ||
      liveState.workItems.length > 0 ||
      liveState.isThinking ||
      liveState.isStreaming;
    const liveAttachedToLastTurn = streaming && liveHasContent;

    return (
      <>
        {turns.map((turn, i) => {
          const isLast = i === turns.length - 1;
          const isActiveTurn = isLast && streaming;
          return (
            <div key={`turn-${i}`} style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
              <div style={{ display: 'flex', justifyContent: 'flex-end' }}>
                <div
                  style={{
                    maxWidth: '82%',
                    padding: '9px 14px',
                    borderRadius: 16,
                    background: 'var(--surface-bg)',
                    border: '1px solid var(--border-color)',
                    color: 'var(--text-primary)',
                    whiteSpace: 'pre-wrap',
                    overflowWrap: 'anywhere',
                  }}
                >
                  {turn.images && turn.images.length > 0 && (
                    <ImageThumbRow
                      images={turn.images
                        .filter((img) => Boolean(img.url))
                        .map((img) => ({ src: img.url as string, alt: img.filename }))}
                      onOpen={(src, alt) => setLightbox({ src, alt })}
                    />
                  )}
                  {turn.user}
                </div>
              </div>
              <HistoryTurnBlock
                turn={turn}
                liveState={liveState}
                streaming={isActiveTurn}
                onInspectAgent={onInspectAgent}
                onInspectDesktop={onInspectDesktop}
                onOpenPreview={onOpenPreview}
              />
              {isActiveTurn && errorText && (
                <div style={{ fontSize: 12.5, color: 'var(--diff-del-text)' }}>{errorText}</div>
              )}
            </div>
          );
        })}

        {!streaming && liveHasContent && !liveAttachedToLastTurn && (
          <div className="zf-msg">
            <div className="zf-msg-avatar">Z</div>
            <div className="zf-msg-body">
              <StreamingBody
                liveState={liveState}
                onInspectAgent={onInspectAgent}
                onInspectDesktop={onInspectDesktop}
                onOpenPreview={onOpenPreview}
              />
            </div>
          </div>
        )}
        {bannerError && <RunErrorBanner message={bannerError} />}
        {lightbox && (
          <ImageLightbox src={lightbox.src} alt={lightbox.alt} onClose={() => setLightbox(null)} />
        )}
      </>
    );
  }

  return (
    <>
      <LegacyTranscript
        history={history}
        liveState={liveState}
        isStreaming={isStreaming}
        onInspectAgent={onInspectAgent}
        onInspectDesktop={onInspectDesktop}
        onOpenPreview={onOpenPreview}
      />
      {lightbox && (
        <ImageLightbox src={lightbox.src} alt={lightbox.alt} onClose={() => setLightbox(null)} />
      )}
    </>
  );
}

function LegacyTranscript({
  history,
  liveState,
  isStreaming,
  onInspectAgent,
  onInspectDesktop,
  onOpenPreview,
}: {
  history: HistoryEvent | null;
  liveState: LiveRunState;
  isStreaming: boolean;
  onInspectAgent?: (info: InspectAgentInfo) => void;
  onInspectDesktop?: () => void;
  onOpenPreview?: (url: string) => void;
}) {
  const messages = history?.messages ?? [];
  const lastMessage = messages.length > 0 ? messages[messages.length - 1] : null;
  const liveText = liveState.streamingText;
  const liveThinking = liveState.thinking;
  const liveWork = liveState.workItems;
  const liveTiles = useMemo(() => groupStepTiles(liveWork), [liveWork]);

  const showLiveAssistant =
    Boolean(liveThinking) ||
    Boolean(liveText) ||
    liveWork.length > 0 ||
    liveState.isThinking ||
    liveState.isStreaming ||
    Boolean(liveState.error);
  const lastAssistantIsLive = lastMessage?.role === 'assistant' && (isStreaming || liveState.isStreaming);
  const showLiveBlock = showLiveAssistant && !lastAssistantIsLive;

  const errorText = liveState.error && !isStreaming ? liveState.error : null;
  const historyError = history?.error && !isStreaming ? history.error : null;
  const bannerError = errorText || historyError;

  return (
    <>
      {messages.map((msg, i) => {
        if (msg.role === 'user') {
          return (
            <div key={`u-${i}`} style={{ display: 'flex', justifyContent: 'flex-end' }}>
              <div
                style={{
                  maxWidth: '82%',
                  padding: '9px 14px',
                  borderRadius: 16,
                  background: 'var(--surface-bg)',
                  border: '1px solid var(--border-color)',
                  color: 'var(--text-primary)',
                  whiteSpace: 'pre-wrap',
                  overflowWrap: 'anywhere',
                }}
              >
                {msg.content}
              </div>
            </div>
          );
        }
        const isLastAssistant = i === messages.length - 1 && lastMessage?.role === 'assistant';
        const streaming = isLastAssistant && (isStreaming || liveState.isStreaming);
        const extraText = streaming && liveText ? liveText : '';
        return (
          <div key={`a-${i}`} className="zf-msg">
            <div className="zf-msg-avatar">Z</div>
            <div className="zf-msg-body">
              {streaming && <ThinkingBlock text={liveThinking} active={liveState.isThinking} />}
              {streaming && liveWork.length > 0 && (
                <div className="zf-work">
                  {liveTiles.map((tile) => {
                    if (tile.kind === 'web-group') {
                      const views: WebStepView[] = tile.steps.map((item) => ({
                        id: item.id,
                        name: item.name,
                        args: item.args,
                        output: item.output,
                        status: item.status,
                      }));
                      return (
                        <WebStepGroupCard
                          key={`web-${views[0]?.id ?? 'group'}`}
                          steps={views}
                          onInspectAgent={onInspectAgent}
                          onInspectDesktop={onInspectDesktop}
                          onOpenPreview={onOpenPreview}
                        />
                      );
                    }
                    return (
                      <ToolCard
                        key={tile.step.id}
                        item={tile.step}
                        onInspectAgent={onInspectAgent}
                        onInspectDesktop={onInspectDesktop}
                        onOpenPreview={onOpenPreview}
                      />
                    );
                  })}
                </div>
              )}
              {(msg.content || extraText) && <Markdown content={(msg.content ?? '') + extraText} />}
              {streaming && errorText && (
                <div style={{ marginTop: 8, fontSize: 12.5, color: 'var(--diff-del-text)' }}>{errorText}</div>
              )}
            </div>
          </div>
        );
      })}

      {showLiveBlock && (
        <div className="zf-msg">
          <div className="zf-msg-avatar">Z</div>
          <div className="zf-msg-body">
            {liveThinking && <ThinkingBlock text={liveThinking} active={liveState.isThinking} />}
            {liveWork.length > 0 && (
              <div className="zf-work">
                {liveTiles.map((tile) => {
                  if (tile.kind === 'web-group') {
                    const views: WebStepView[] = tile.steps.map((item) => ({
                      id: item.id,
                      name: item.name,
                      args: item.args,
                      output: item.output,
                      status: item.status,
                    }));
                    return (
                      <WebStepGroupCard
                        key={`web-${views[0]?.id ?? 'group'}`}
                        steps={views}
                        onInspectAgent={onInspectAgent}
                        onInspectDesktop={onInspectDesktop}
                        onOpenPreview={onOpenPreview}
                      />
                    );
                  }
                  return (
                    <ToolCard
                      key={tile.step.id}
                      item={tile.step}
                      onInspectAgent={onInspectAgent}
                      onInspectDesktop={onInspectDesktop}
                      onOpenPreview={onOpenPreview}
                    />
                  );
                })}
              </div>
            )}
            {liveText && <Markdown content={liveText} />}
            {liveState.isThinking && !liveText && !liveThinking && (
              <div className="zf-thinking">
                <span className="zf-thinking-dot" />
                <span>Thinking…</span>
              </div>
            )}
            {errorText && (
              <div style={{ marginTop: 8, fontSize: 12.5, color: 'var(--diff-del-text)' }}>{errorText}</div>
            )}
          </div>
        </div>
      )}
      {bannerError && <RunErrorBanner message={bannerError} />}
    </>
  );
}

function PillComposer({
  value,
  onChange,
  onSubmit,
  onStop,
  isStreaming,
  modelConfig,
  onModelConfigChange,
  onManageModels,
  sandboxMode,
  onSandboxModeChange,
  activeWorkspace,
  gitBranch,
  liveState,
  lastTokensPerSec,
  context,
  usage,
  activeRunId,
  onCompacted,
  bots,
  pendingImages,
  onAddImages,
  onRemoveImage,
  onCompactNow,
  onPickSlashCommand,
  skills,
  taRef,
  handsFree,
  onHandsFreeChange,
  onVoiceControl,
  onVoiceListeningChange,
  onVoiceText,
}: {
  value: string;
  onChange: (value: string) => void;
  onSubmit: () => void;
  onStop: () => void;
  isStreaming: boolean;
  modelConfig: ModelConfig | null;
  onModelConfigChange: (cfg: ModelConfig) => void;
  onManageModels?: () => void;
  sandboxMode: SandboxMode;
  onSandboxModeChange: (mode: SandboxMode) => void;
  activeWorkspace: string;
  gitBranch?: string | null;
  liveState: LiveRunState;
  lastTokensPerSec?: number | null;
  context: ContextBreakdown | null;
  usage?: HistoryUsage | null;
  activeRunId: string | null;
  onCompacted: (history: HistoryEvent | null) => void;
  bots: BotInfo[];
  pendingImages: PendingImage[];
  onAddImages: (files: File[]) => void;
  onRemoveImage: (id: string) => void;
  onCompactNow: () => void;
  onPickSlashCommand: (item: SlashMenuItem, rest: string) => void;
  skills: SkillInfo[];
  taRef: React.RefObject<HTMLTextAreaElement | null>;
  handsFree: boolean;
  onHandsFreeChange: (next: boolean) => void;
  onVoiceControl: (control: VoiceInputControl) => void;
  onVoiceListeningChange: (listening: boolean) => void;
  onVoiceText: (text: string) => void;
}) {
  const fileRef = useRef<HTMLInputElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const sandboxRef = useRef<HTMLDivElement>(null);
  const [modelOpen, setModelOpen] = useState(false);
  const [effortOpen, setEffortOpen] = useState(false);
  const [sandboxOpen, setSandboxOpen] = useState(false);
  const [slashOpen, setSlashOpen] = useState(false);
  const [slashDismissed, setSlashDismissed] = useState(false);
  const [slashIndex, setSlashIndex] = useState(0);
  const [dragOver, setDragOver] = useState(false);
  const [mentionQuery, setMentionQuery] = useState<string | null>(null);
  const [mentionStart, setMentionStart] = useState(-1);
  const [mentionIndex, setMentionIndex] = useState(0);

  const showSlash = slashOpen && !slashDismissed && value.startsWith('/') && !value.includes('\n') && !value.includes(' ');
  const slashQuery = showSlash ? value.slice(1).toLowerCase() : '';
  const slashItems = useMemo(
    () => (showSlash ? filterSlashItems(slashQuery, skills) : []),
    [showSlash, slashQuery, skills],
  );

  const matchingBots = useMemo(() => {
    if (mentionQuery === null) return [];
    const q = mentionQuery.toLowerCase();
    return bots.filter((b) => {
      if (b.enabled === false) return false;
      const handle = (b.handle ?? '').toLowerCase();
      const name = (b.name ?? '').toLowerCase();
      return !q || handle.includes(q) || name.includes(q);
    });
  }, [mentionQuery, bots]);
  const showMention = mentionQuery !== null && matchingBots.length > 0 && !showSlash;

  const pickMention = (bot: BotInfo) => {
    const handle = displayHandle(bot).replace(/^@/, '');
    const start = mentionStart >= 0 ? mentionStart : value.length;
    const before = value.slice(0, start);
    const after = value.slice(start).replace(/^@[^\s]*/, '');
    onChange(`${before}@${handle} ${after}`);
    setMentionQuery(null);
    setMentionStart(-1);
    setMentionIndex(0);
    window.requestAnimationFrame(() => taRef.current?.focus());
  };

  const syncMention = (next: string, caret: number) => {
    const upto = next.slice(0, caret);
    const match = /(^|\s)@([A-Za-z0-9_.-]*)$/.exec(upto);
    if (match) {
      // `match.index` points at the leading whitespace (or 0); the `@` is +1.
      const atPos = match.index + match[1].length;
      setMentionStart(atPos);
      setMentionQuery(match[2]);
      setMentionIndex(0);
    } else {
      setMentionStart(-1);
      setMentionQuery(null);
    }
  };

  useEffect(() => {
    const ta = taRef.current;
    if (!ta) return;
    ta.style.height = 'auto';
    ta.style.height = `${Math.min(ta.scrollHeight, 180)}px`;
  }, [value]);

  useEffect(() => {
    if (!modelOpen && !effortOpen && !sandboxOpen) return;
    const onDown = (ev: MouseEvent) => {
      const target = ev.target as Node;
      if (popRef.current && !popRef.current.contains(target)) {
        setModelOpen(false);
        setEffortOpen(false);
      }
      if (sandboxRef.current && !sandboxRef.current.contains(target)) {
        setSandboxOpen(false);
      }
    };
    document.addEventListener('mousedown', onDown);
    return () => document.removeEventListener('mousedown', onDown);
  }, [modelOpen, effortOpen, sandboxOpen]);

  const activeProfile =
    modelConfig?.active_profile ||
    modelConfig?.profiles?.find((p) => p.active)?.id ||
    modelConfig?.profiles?.[0]?.id ||
    'default';
  const profilesList = modelConfig?.profiles ?? [];
  const activeProfileObj = profilesList.find((p) => p.id === activeProfile) ?? profilesList[0];
  const activeLabel = modelProfileLabel(activeProfileObj);
  const effort = modelConfig?.reasoning_effort ?? 'auto';
  const supportedRaw = Array.isArray(modelConfig?.supported_efforts)
    ? modelConfig.supported_efforts
    : [];
  const efforts =
    supportedRaw.length > 0 ? supportedRaw.map(String) : [...REASONING_LEVELS];

  const selectModel = (profileId: string) => {
    if (!modelConfig) return;
    onModelConfigChange({ ...modelConfig, active_profile: profileId });
    setModelOpen(false);
  };

  const selectEffort = (level: string) => {
    if (!modelConfig) return;
    onModelConfigChange({ ...modelConfig, reasoning_effort: level });
    setEffortOpen(false);
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (showMention) {
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        setMentionIndex((i) => (i + 1) % matchingBots.length);
        return;
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault();
        setMentionIndex((i) => (i - 1 + matchingBots.length) % matchingBots.length);
        return;
      }
      if (e.key === 'Enter' || e.key === 'Tab') {
        e.preventDefault();
        const picked = matchingBots[Math.min(mentionIndex, matchingBots.length - 1)];
        if (picked) pickMention(picked);
        return;
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        setMentionQuery(null);
        setMentionStart(-1);
        return;
      }
    }
    if (showSlash && slashItems.length > 0) {
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        setSlashIndex((i) => (i + 1) % slashItems.length);
        return;
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault();
        setSlashIndex((i) => (i - 1 + slashItems.length) % slashItems.length);
        return;
      }
      if ((e.key === 'Enter' && !e.shiftKey) || e.key === 'Tab') {
        e.preventDefault();
        const picked = slashItems[Math.min(slashIndex, slashItems.length - 1)];
        if (picked) onPickSlashCommand(picked, '');
        setSlashDismissed(true);
        return;
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        setSlashDismissed(true);
        return;
      }
    }
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      onSubmit();
    }
  };

  return (
    <div className="zf-composer-wrap">
      <div style={{ maxWidth: 820, margin: '0 auto' }}>
        {handsFree ? (
          <div className="zf-handsfree-bar" role="status" aria-live="polite">
            <span className="zf-handsfree-dot" aria-hidden="true" />
            <span className="zf-handsfree-label">Live Voice</span>
            <span className="zf-handsfree-sub">
              speak naturally, pauses auto-send · ⌥Space to stop
            </span>
          </div>
        ) : null}
        <div style={{ position: 'relative' }}>
          {showSlash && (
            <SlashCommandMenu
              items={slashItems}
              activeIndex={Math.min(slashIndex, Math.max(0, slashItems.length - 1))}
              onHover={setSlashIndex}
              onPick={(item) => {
                const rest = value.trim().startsWith(item.name) ? value.trim().slice(item.name.length).trim() : '';
                onPickSlashCommand(item, rest);
                setSlashDismissed(true);
              }}
              emptyHint={`No commands matching "${value}"`}
            />
          )}

          {showMention && (
            <div
              role="listbox"
              aria-label="Mention a bot"
              style={{
                position: 'absolute',
                zIndex: 50,
                left: 12,
                bottom: 'calc(100% + 8px)',
                minWidth: 280,
                maxHeight: 280,
                overflowY: 'auto',
                background: 'var(--canvas-bg)',
                border: '1px solid var(--border-color)',
                borderRadius: 12,
                boxShadow: 'var(--shadow-pop)',
                padding: 6,
                display: 'flex',
                flexDirection: 'column',
                gap: 2,
              }}
            >
              <div className="zf-mention-hint">
                <BotIcon size={11} /> Mention a bot to hand off this message
              </div>
              {matchingBots.map((bot, i) => {
                const tone = liveStatusOf(bot);
                return (
                  <button
                    key={bot.id}
                    type="button"
                    role="option"
                    aria-selected={i === mentionIndex}
                    onMouseEnter={() => setMentionIndex(i)}
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => pickMention(bot)}
                    style={{
                      display: 'flex',
                      alignItems: 'center',
                      gap: 9,
                      textAlign: 'left',
                      padding: '5px 8px',
                      borderRadius: 8,
                      background: i === mentionIndex ? 'var(--surface-active)' : undefined,
                    }}
                  >
                    <span className="zf-bot-avatar sm">{bot.avatar || '🤖'}</span>
                    <span style={{ display: 'flex', flexDirection: 'column', minWidth: 0, flex: 1 }}>
                      <span
                        style={{
                          fontSize: 12.5,
                          fontWeight: 600,
                          color: 'var(--text-primary)',
                          overflow: 'hidden',
                          textOverflow: 'ellipsis',
                          whiteSpace: 'nowrap',
                        }}
                      >
                        {bot.name}
                      </span>
                      <span style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                        {displayHandle(bot)}
                      </span>
                    </span>
                    <span
                      className={`zf-mention-status ${tone}`}
                      title={liveStatusLabel(tone)}
                    >
                      <span className={`zf-bot-dot ${tone}`} />
                      {liveStatusLabel(tone)}
                    </span>
                  </button>
                );
              })}
            </div>
          )}

          <div
            className="zf-composer"
            style={{
              flexDirection: 'column',
              alignItems: 'stretch',
              borderRadius: 22,
              padding: '10px 12px 8px',
              outline: dragOver ? '2px dashed var(--accent)' : undefined,
              outlineOffset: dragOver ? 2 : undefined,
              transition: 'outline-color 120ms ease',
            }}
            onDragOver={(e) => {
              if (!dragHasImages(e)) return;
              e.preventDefault();
              e.dataTransfer.dropEffect = 'copy';
              setDragOver(true);
            }}
            onDragLeave={(e) => {
              if (e.currentTarget.contains(e.relatedTarget as Node | null)) return;
              setDragOver(false);
            }}
            onDrop={(e) => {
              if (!dragHasImages(e)) return;
              e.preventDefault();
              setDragOver(false);
              const files = imageFilesFromDrop(e.dataTransfer);
              if (files.length > 0) onAddImages(files);
            }}
          >
            {dragOver && (
              <div
                style={{
                  padding: '4px 4px 8px',
                  fontSize: 12,
                  fontWeight: 550,
                  color: 'var(--accent)',
                  textAlign: 'center',
                }}
              >
                Drop images to attach
              </div>
            )}
            <ImageAttachmentStrip images={pendingImages} onRemove={onRemoveImage} />
            <textarea
              ref={taRef}
              value={value}
              rows={1}
              placeholder="Ask ZenForge to build, code, or explain anything… (/ for commands)"
              onChange={(e) => {
                const next = e.target.value;
                onChange(next);
                setSlashDismissed(false);
                if (next.startsWith('/') && !next.includes(' ')) {
                  setSlashOpen(true);
                  setSlashIndex(0);
                } else {
                  setSlashOpen(false);
                }
                syncMention(next, e.target.selectionStart ?? next.length);
              }}
              onPaste={(e) => {
                const files = imageFilesFromClipboard(e.clipboardData);
                if (files.length > 0) {
                  e.preventDefault();
                  onAddImages(files);
                }
              }}
              onKeyDown={handleKeyDown}
            />

            <div className="zf-composer-toolbar">
              <div className="zf-composer-tools-left">
              <div ref={popRef} style={{ display: 'flex', alignItems: 'center', gap: 4, flexWrap: 'wrap', minWidth: 0 }}>
                <div style={{ position: 'relative', minWidth: 0, maxWidth: 185 }}>
                <button
                  type="button"
                  onClick={() => {
                    setModelOpen((v) => !v);
                    setEffortOpen(false);
                    setSandboxOpen(false);
                  }}
                  style={{
                    display: 'inline-flex',
                    alignItems: 'center',
                    gap: 5,
                    padding: '4px 9px',
                    borderRadius: 999,
                    border: '1px solid var(--border-color)',
                    background: 'var(--surface-bg)',
                    fontSize: 12,
                    color: 'var(--text-secondary)',
                    maxWidth: '100%',
                    minWidth: 0,
                    whiteSpace: 'nowrap',
                  }}
                  title="Model"
                >
                  <span
                    style={{
                      fontWeight: 600,
                      minWidth: 0,
                      overflow: 'hidden',
                      textOverflow: 'ellipsis',
                      whiteSpace: 'nowrap',
                    }}
                  >
                    {activeLabel}
                  </span>
                  {activeProfileObj && (
                    <span
                      style={{
                        fontSize: 10,
                        textTransform: 'uppercase',
                        letterSpacing: '0.03em',
                        color: 'var(--text-muted)',
                        flexShrink: 0,
                      }}
                    >
                      {activeProfileObj.provider}
                    </span>
                  )}
                  <ChevronDown size={12} style={{ flexShrink: 0 }} />
                </button>

                {modelOpen && (
                  <div
                    style={{
                      position: 'absolute',
                      zIndex: 60,
                      left: 0,
                      bottom: 'calc(100% + 6px)',
                      minWidth: 200,
                      maxHeight: 260,
                      overflowY: 'auto',
                      background: 'var(--canvas-bg)',
                      border: '1px solid var(--border-color)',
                      borderRadius: 12,
                      boxShadow: 'var(--shadow-pop)',
                      padding: 6,
                      display: 'flex',
                      flexDirection: 'column',
                      gap: 2,
                    }}
                  >
                    {profilesList.length === 0 && (
                      <div style={{ padding: '6px 8px', fontSize: 12, color: 'var(--text-muted)' }}>No profiles configured</div>
                    )}
                    {profilesList.map((profile: ModelProfile, idx) => {
                      const id = profile.id || `profile-${idx}`;
                      const label = modelProfileLabel(profile);
                      const active = id === activeProfile;
                      return (
                        <button
                          key={id}
                          type="button"
                          onClick={() => selectModel(id)}
                          style={{
                            textAlign: 'left',
                            padding: '6px 8px',
                            borderRadius: 8,
                            fontSize: 12.5,
                            background: active ? 'var(--surface-active)' : undefined,
                            color: active ? 'var(--text-primary)' : 'var(--text-secondary)',
                            fontWeight: active ? 550 : 400,
                            display: 'flex',
                            alignItems: 'center',
                            justifyContent: 'space-between',
                            gap: 10,
                          }}
                        >
                          <span
                            style={{
                              display: 'inline-flex',
                              alignItems: 'center',
                              gap: 6,
                              minWidth: 0,
                            }}
                          >
                            <span
                              style={{
                                overflow: 'hidden',
                                textOverflow: 'ellipsis',
                                whiteSpace: 'nowrap',
                              }}
                            >
                              {label}
                            </span>
                            {profile.provider && (
                              <span
                                style={{
                                  fontSize: 10,
                                  textTransform: 'uppercase',
                                  letterSpacing: '0.03em',
                                  color: 'var(--text-muted)',
                                  whiteSpace: 'nowrap',
                                }}
                              >
                                {profile.provider}
                              </span>
                            )}
                          </span>
                          {active && <Check size={13} color="var(--accent)" />}
                        </button>
                      );
                    })}
                    {onManageModels && (
                      <>
                        <div
                          style={{
                            height: 1,
                            background: 'var(--border-color)',
                            margin: '4px 2px',
                          }}
                        />
                        <button
                          type="button"
                          onClick={() => {
                            setModelOpen(false);
                            onManageModels();
                          }}
                          style={{
                            textAlign: 'left',
                            padding: '6px 8px',
                            borderRadius: 8,
                            fontSize: 12,
                            fontWeight: 550,
                            color: 'var(--accent)',
                          }}
                        >
                          + Manage Models…
                        </button>
                      </>
                    )}
                  </div>
                )}
                </div>

                <div style={{ position: 'relative' }}>
                <button
                  type="button"
                  onClick={() => {
                    setEffortOpen((v) => !v);
                    setModelOpen(false);
                    setSandboxOpen(false);
                  }}
                  style={{
                    display: 'inline-flex',
                    alignItems: 'center',
                    gap: 5,
                    padding: '4px 9px',
                    borderRadius: 999,
                    border: '1px solid var(--border-color)',
                    background: 'var(--surface-bg)',
                    fontSize: 12,
                    color: 'var(--text-secondary)',
                  }}
                  title="Reasoning effort"
                >
                  <Brain size={12} />
                  {effortLabel(effort)}
                  <ChevronDown size={12} />
                </button>

                {effortOpen && (
                  <div
                    style={{
                      position: 'absolute',
                      zIndex: 60,
                      left: 0,
                      bottom: 'calc(100% + 6px)',
                      minWidth: 170,
                      background: 'var(--canvas-bg)',
                      border: '1px solid var(--border-color)',
                      borderRadius: 12,
                      boxShadow: 'var(--shadow-pop)',
                      padding: 6,
                      display: 'flex',
                      flexDirection: 'column',
                      gap: 2,
                    }}
                  >
                    {efforts.map((level) => {
                      const active = level === effort;
                      return (
                        <button
                          key={level}
                          type="button"
                          onClick={() => selectEffort(level)}
                          style={{
                            textAlign: 'left',
                            padding: '6px 8px',
                            borderRadius: 8,
                            fontSize: 12.5,
                            background: active ? 'var(--surface-active)' : undefined,
                            color: active ? 'var(--text-primary)' : 'var(--text-secondary)',
                            fontWeight: active ? 550 : 400,
                            display: 'flex',
                            alignItems: 'center',
                            justifyContent: 'space-between',
                            gap: 10,
                          }}
                        >
                          <span>{effortLabel(level)}</span>
                          {active && <Check size={13} color="var(--accent)" />}
                        </button>
                      );
                    })}
                  </div>
                )}
                </div>
              </div>

              <SpeedBadge liveState={liveState} lastTokensPerSec={lastTokensPerSec} />

              <ContextWindowPill
                context={
                  context ?? {
                    limit_tokens: modelConfig?.context_window ?? 1_000_000,
                    system_prompt_tokens: 0,
                    system_tools_tokens: 0,
                    skills_tokens: 0,
                    skills_count: 0,
                    messages_tokens: liveState.totalTokens,
                    used_tokens: liveState.totalTokens,
                    percent: Math.min(
                      100,
                      (liveState.totalTokens / (modelConfig?.context_window ?? 1_000_000)) * 100,
                    ),
                  }
                }
                usage={usage}
                activeRunId={activeRunId}
                onCompacted={onCompacted}
              />

              <div ref={sandboxRef} style={{ position: 'relative' }}>
                <button
                  type="button"
                  onClick={() => {
                    setSandboxOpen((v) => !v);
                    setModelOpen(false);
                    setEffortOpen(false);
                  }}
                  title="Execution permission mode"
                  aria-label="Sandbox mode"
                  style={{
                    display: 'inline-flex',
                    alignItems: 'center',
                    gap: 5,
                    padding: '4px 9px',
                    borderRadius: 999,
                    border: '1px solid var(--border-color)',
                    background: 'var(--surface-bg)',
                    fontSize: 12,
                    color: 'var(--text-secondary)',
                  }}
                >
                  <span>
                    {sandboxMode === 'default'
                      ? 'Auto'
                      : sandboxMode === 'read-only'
                        ? 'Read Only'
                        : sandboxMode === 'workspace-write'
                          ? 'Workspace'
                          : 'Full Access'}
                  </span>
                  <ChevronDown size={12} />
                </button>
                {sandboxOpen && (
                  <div
                    style={{
                      position: 'absolute',
                      zIndex: 60,
                      left: 0,
                      bottom: 'calc(100% + 6px)',
                      minWidth: 230,
                      background: 'var(--canvas-bg)',
                      border: '1px solid var(--border-color)',
                      borderRadius: 12,
                      boxShadow: 'var(--shadow-pop)',
                      padding: 6,
                      display: 'flex',
                      flexDirection: 'column',
                      gap: 2,
                    }}
                  >
                    {(
                      [
                        { id: 'default', label: 'Auto', desc: 'Safe defaults, ask before risky shell' },
                        { id: 'read-only', label: 'Read Only', desc: 'Inspect & answer without file edits' },
                        { id: 'workspace-write', label: 'Workspace', desc: 'Edit files inside current workspace' },
                        { id: 'full-access', label: 'Full Access', desc: 'Unrestricted shell & filesystem' },
                      ] as const
                    ).map((item) => {
                      const active = sandboxMode === item.id;
                      return (
                        <button
                          key={item.id}
                          type="button"
                          onClick={() => {
                            onSandboxModeChange(item.id);
                            setSandboxOpen(false);
                          }}
                          style={{
                            textAlign: 'left',
                            padding: '6px 8px',
                            borderRadius: 8,
                            background: active ? 'var(--surface-active)' : undefined,
                            color: active ? 'var(--text-primary)' : 'var(--text-secondary)',
                            display: 'flex',
                            alignItems: 'center',
                            justifyContent: 'space-between',
                            gap: 10,
                          }}
                        >
                          <span style={{ display: 'flex', flexDirection: 'column', gap: 1 }}>
                            <span style={{ fontSize: 12.5, fontWeight: active ? 600 : 500 }}>
                              {item.label}
                            </span>
                            <span style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                              {item.desc}
                            </span>
                          </span>
                          {active && <Check size={13} color="var(--accent)" />}
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>
              </div>

              <div className="zf-composer-tools-right">
                <input
                  ref={fileRef}
                  type="file"
                  accept="image/*"
                  multiple
                  style={{ display: 'none' }}
                  onChange={(e) => {
                    const files = Array.from(e.target.files ?? []);
                    if (files.length > 0) onAddImages(files);
                    e.target.value = '';
                  }}
                />
                <button
                  type="button"
                  className="zf-icon-btn"
                  onClick={() => fileRef.current?.click()}
                  title="Attach image"
                  aria-label="Attach image"
                >
                  <Camera size={15} />
                </button>

                <VoiceButton
                  handsFree={handsFree}
                  onHandsFreeChange={onHandsFreeChange}
                  onControl={onVoiceControl}
                  onListeningChange={onVoiceListeningChange}
                  onPartial={(text) => {
                    const clean = text.trim();
                    if (!clean) {
                      // Empty partial after "Transcribing…" means no speech
                      // was recognized: clear the placeholder back to empty.
                      if (value.trim() === 'Transcribing…') onChange('');
                      return;
                    }
                    onVoiceText(clean);
                    onChange(clean);
                  }}
                  onFinal={(text) => {
                    const clean = text.trim();
                    if (!clean) return;
                    onVoiceText(clean);
                    onChange(clean);
                  }}
                />

                {isStreaming ? (
                  <>
                    {value.trim().length > 0 && (
                      <button
                        type="button"
                        className="zf-send-btn"
                        onClick={onSubmit}
                        title="Steer running task (Enter)"
                        aria-label="Steer running task"
                      >
                        <Send size={15} />
                      </button>
                    )}
                    <button type="button" className="zf-send-btn" onClick={onStop} title="Stop" aria-label="Stop">
                      <Square size={14} fill="currentColor" />
                    </button>
                  </>
                ) : (
                  <button
                    type="button"
                    className="zf-send-btn"
                    onClick={onSubmit}
                    disabled={!value.trim() && pendingImages.length === 0}
                    title="Send"
                    aria-label="Send"
                  >
                    <Send size={15} />
                  </button>
                )}
              </div>
            </div>
          </div>
        </div>

        <div
          style={{
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'center',
            gap: 8,
            marginTop: 8,
            fontSize: 11.5,
            color: 'var(--text-muted)',
          }}
        >
          <span>Local</span>
          <span>·</span>
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}>
            <Folder size={12} />
            {activeWorkspace ? basename(activeWorkspace) : 'workspace'}
          </span>
          {gitBranch && (
            <>
              <span>·</span>
              <span style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}>
                <GitBranch size={12} />
                {gitBranch}
              </span>
            </>
          )}
        </div>
      </div>
    </div>
  );
}

export function ChatView(props: Props) {
  const {
    runs,
    activeRunId,
    history,
    historyLoading,
    liveState,
    lastTokensPerSec,
    isStreaming,
    onSubmit,
    onStop,
    onHistoryUpdated,
    onNewConversation,
    onOpenSettings,
    onManageModels,
    onClear,
    activeWorkspace,
    gitBranch,
    modelConfig,
    onModelConfigChange,
    sandboxMode,
    onSandboxModeChange,
    rightOpen,
    onToggleRight,
    pendingApprovals,
    onOpenMobileMenu,
    onInspectAgent,
    onInspectDesktop,
    onSaveAsBot,
    savingAsBot,
    onOpenPreview,
    skills,
    controlMode,
    onControlModeChange,
  } = props;
  const effectiveRunId = activeRunId;

  const [input, setInput] = useState('');
  const [pendingImages, setPendingImages] = useState<PendingImage[]>([]);
  const inputRef = useRef<HTMLTextAreaElement | null>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const stickToBottomRef = useRef(true);
  const [showJumpBottom, setShowJumpBottom] = useState(false);
  const [bots, setBots] = useState<BotInfo[]>([]);

  // ---------- Hands-free live voice & Skydive Control Mode (no TTS) ----------
  const [innerControlMode, setInnerControlMode] = useState(false);
  const isControlMode = controlMode ?? innerControlMode;
  const controlModeRef = useRef(isControlMode);
  controlModeRef.current = isControlMode;
  const setControlMode = (next: boolean | ((prev: boolean) => boolean)) => {
    const resolved = typeof next === 'function' ? next(controlModeRef.current) : next;
    controlModeRef.current = resolved;
    setInnerControlMode(resolved);
    onControlModeChange?.(resolved);
  };
  const [vlaWarmupStatus, setVlaWarmupStatus] = useState('');
  const [steerNotice, setSteerNotice] = useState('');
  const steerNoticeTimerRef = useRef<number | null>(null);
  const effectiveRunIdRef = useRef(effectiveRunId);
  effectiveRunIdRef.current = effectiveRunId;
  const [handsFree, setHandsFree] = useState(false);
  const [voiceListening, setVoiceListening] = useState(false);
  const voiceControlRef = useRef<VoiceInputControl | null>(null);
  const handsFreeRef = useRef(handsFree);
  handsFreeRef.current = handsFree;
  const streaming = isStreaming || liveState.isStreaming;
  const streamingRef = useRef(streaming);
  streamingRef.current = streaming;
  const voiceListeningRef = useRef(voiceListening);
  voiceListeningRef.current = voiceListening;
  const inputRefLatest = useRef(input);
  inputRefLatest.current = input;
  const submitRef = useRef<(overrideRaw?: string, forceSubmit?: boolean) => void>(() => {});
  const autoSendTimerRef = useRef<number | null>(null);
  const restartTimerRef = useRef<number | null>(null);
  const pendingSendRef = useRef<string | null>(null);
  const inputDirtyRef = useRef(false);

  // ---------- Direct ComputerUseSession control from the floating Control Bar ----------
  // The Control Bar is wired straight to `/computer/session/*`, fully decoupled
  // from the outer coding chat agent (no `/runs` traffic while in Control Mode).
  const [directSession, setDirectSession] = useState<ComputerSessionStatus>({
    active: false,
    session: null,
  });
  const directSessionRef = useRef<ComputerSessionStatus>({ active: false, session: null });
  directSessionRef.current = directSession;
  const [directBusy, setDirectBusy] = useState(false);
  const [directStatusText, setDirectStatusText] = useState('');
  const [directNotice, setDirectNotice] = useState('');
  const directNoticeTimerRef = useRef<number | null>(null);

  const showDirectNotice = (text: string) => {
    setDirectNotice(text);
    if (directNoticeTimerRef.current != null) {
      window.clearTimeout(directNoticeTimerRef.current);
    }
    directNoticeTimerRef.current = window.setTimeout(() => {
      directNoticeTimerRef.current = null;
      setDirectNotice('');
    }, 3200);
  };

  // Poll the independent computer session every 600ms while Control Mode is on
  // so the HUD pill reflects live frames/actions/latency and terminal details.
  useEffect(() => {
    if (!isControlMode) return;
    let cancelled = false;
    const poll = async () => {
      try {
        const res = await api.computerSession();
        if (cancelled) return;
        directSessionRef.current = res;
        setDirectSession(res);
      } catch {
        /* session polling is best-effort */
      }
    };
    void poll();
    const timer = window.setInterval(() => void poll(), 600);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [isControlMode]);

  /** Submit text/voice from the Control Bar directly to the autonomous
   * computer session: steer an active session, otherwise start a new one. */
  const submitDirectComputer = async (text: string) => {
    if (!text) return;
    setDirectBusy(true);
    setDirectStatusText('Starting…');
    try {
      if (directSessionRef.current.active) {
        const res = await api.steerComputerSession(text);
        if (res.steered) {
          showDirectNotice(`Steered: ${text}`);
          setDirectStatusText('');
        } else {
          const started = await api.startComputerSession(text);
          setDirectStatusText(`Started · ${started.session_id}`);
        }
      } else {
        const started = await api.startComputerSession(text);
        setDirectStatusText(`Started · ${started.session_id}`);
      }
      try {
        const res = await api.computerSession();
        directSessionRef.current = res;
        setDirectSession(res);
      } catch {
        /* ignore */
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setDirectStatusText(`Error: ${message}`);
    } finally {
      setDirectBusy(false);
    }
  };

  const stopDirectComputer = async () => {
    if (!directSessionRef.current.active) return;
    setDirectStatusText('Stopping…');
    try {
      await api.stopComputerSession();
      const res = await api.computerSession();
      directSessionRef.current = res;
      setDirectSession(res);
    } catch {
      /* ignore */
    }
    setDirectStatusText('');
  };

  useEffect(() => {
    let cancelled = false;
    api
      .bots()
      .then((res) => {
        if (!cancelled) setBots(res.bots ?? []);
      })
      .catch(() => {
        /* bot mentions are optional */
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const turnCount = history?.turns?.length ?? 0;
  const messageCount = history?.messages?.length ?? 0;
  const canSaveAsBot = Boolean(activeRunId) && (turnCount > 0 || messageCount > 0) && Boolean(onSaveAsBot);

  const activeRun = useMemo(
    () => runs.find((r) => r.run_id === activeRunId) ?? null,
    [runs, activeRunId],
  );

  const jumpToBottom = () => {
    const el = scrollRef.current;
    stickToBottomRef.current = true;
    setShowJumpBottom(false);
    if (!el) return;
    const reduceMotion =
      typeof window !== 'undefined' &&
      typeof window.matchMedia === 'function' &&
      window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    if (reduceMotion) {
      el.scrollTop = el.scrollHeight;
    } else {
      el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' });
    }
  };

  const handleScroll = () => {
    const el = scrollRef.current;
    if (!el) return;
    const gap = el.scrollHeight - el.scrollTop - el.clientHeight;
    if (gap > 64) {
      stickToBottomRef.current = false;
      setShowJumpBottom(true);
    } else if (gap <= 40) {
      stickToBottomRef.current = true;
      setShowJumpBottom(false);
    }
  };

  // A new or switched run starts pinned to the bottom.
  useEffect(() => {
    stickToBottomRef.current = true;
    setShowJumpBottom(false);
  }, [activeRunId]);

  useEffect(() => {
    if (!stickToBottomRef.current) return;
    const el = scrollRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [
    history,
    liveState.streamingText,
    liveState.thinking,
    liveState.workItems.length,
    liveState.isStreaming,
    activeRunId,
  ]);

  const handleCompacted = (nextHistory: HistoryEvent | null) => {
    if (nextHistory) onHistoryUpdated?.(nextHistory);
  };

  const compactNow = () => {
    setInput('');
    if (!effectiveRunId) return;
    void api
      .compactRun(effectiveRunId)
      .then(async (result) => {
        if (!result.compacted) return;
        const nextHistory = await api.runHistory(effectiveRunId).catch(() => null);
        if (nextHistory) onHistoryUpdated?.(nextHistory);
      })
      .catch(() => {});
  };

  const addImageFiles = (files: File[]) => {
    if (files.length === 0) return;
    void Promise.all(files.map((f) => fileToImageAttachment(f).catch(() => null))).then((loaded) => {
      const good = loaded.filter((x): x is PendingImage => Boolean(x));
      if (good.length === 0) return;
      setPendingImages((prev) => [...prev, ...good]);
      window.requestAnimationFrame(() => inputRef.current?.focus());
    });
  };

  const removePendingImage = (id: string) => {
    setPendingImages((prev) => prev.filter((img) => img.id !== id));
  };

  const clearPendingImages = () => setPendingImages([]);

  /** Handles picking an entry from the slash palette. Immediate commands act
   * now; prompt-mode commands fill the composer and focus it. */
  const pickSlashCommand = (item: SlashMenuItem, rest: string) => {
    if (item.immediate) {
      setInput('');
      if (item.name === '/compact') compactNow();
      else if (item.name === '/save-bot' && onSaveAsBot && canSaveAsBot) onSaveAsBot();
      return;
    }
    const argText = rest.trim();
    if (argText) {
      // User already typed arguments: submit immediately with the command.
      submit(`${item.name} ${argText}`, true);
      return;
    }
    setInput(`${item.name} `);
    window.requestAnimationFrame(() => {
      const ta = inputRef.current;
      ta?.focus();
      const end = ta?.value.length ?? 0;
      ta?.setSelectionRange(end, end);
    });
  };

  const showSteerNotice = (text: string) => {
    setSteerNotice(`Steered: ${text}`);
    if (steerNoticeTimerRef.current != null) {
      window.clearTimeout(steerNoticeTimerRef.current);
    }
    steerNoticeTimerRef.current = window.setTimeout(() => {
      steerNoticeTimerRef.current = null;
      setSteerNotice('');
    }, 3200);
  };

  const steerActiveRun = (prompt: string) => {
    const runId = effectiveRunIdRef.current;
    if (!runId) {
      onSubmit(prompt);
      return;
    }
    showSteerNotice(prompt);
    void api
      .steerRun(runId, prompt)
      .then((res) => {
        if (!res.steered) onSubmit(prompt);
      })
      .catch(() => {
        // Run likely just completed before steer arrived — send as normal turn.
        if (!streamingRef.current) onSubmit(prompt);
      });
  };

  const submit = (overrideRaw?: string, forceSubmit = false) => {
    const raw = (overrideRaw ?? input).trim();
    const hasImages = pendingImages.length > 0;
    if (!raw && !hasImages) return;
    if (isStreaming || streamingRef.current) {
      if (!raw) return;
      setInput('');
      inputDirtyRef.current = false;
      steerActiveRun(raw);
      return;
    }
    let prompt = raw;
    if (raw.startsWith('/') && !forceSubmit) {
      const [cmd, ...rest] = raw.split(/\s+/);
      const args = rest.join(' ').trim();
      switch (cmd) {
        case '/new':
          onNewConversation();
          setInput('');
          return;
        case '/compact':
          compactNow();
          return;
        case '/save-bot':
          setInput('');
          if (onSaveAsBot && canSaveAsBot) onSaveAsBot();
          return;
        case '/settings':
          onOpenSettings();
          setInput('');
          return;
        case '/clear':
          setInput('');
          return;
        case '/web':
        case '/team':
        case '/desktop':
          if (!args) return;
          prompt = args;
          break;
        default:
          break;
      }
    }
    if (!prompt && hasImages) prompt = 'Please inspect the attached image(s).';
    const images = pendingToInput(pendingImages);
    const optimisticImages: TurnImageMeta[] | undefined = hasImages
      ? pendingImages.map((img) => ({
          url: img.previewUrl,
          media_type: img.media_type,
          filename: img.filename,
        }))
      : undefined;
    stickToBottomRef.current = true;
    setShowJumpBottom(false);
    onSubmit(prompt, images.length > 0 ? images : undefined, optimisticImages);
    setInput('');
    inputDirtyRef.current = false;
    clearPendingImages();
  };
  submitRef.current = submit;

  // ---------- Hands-free live voice orchestration ----------
  const clearAutoSendTimer = () => {
    if (autoSendTimerRef.current != null) {
      window.clearTimeout(autoSendTimerRef.current);
      autoSendTimerRef.current = null;
    }
  };
  const clearRestartTimer = () => {
    if (restartTimerRef.current != null) {
      window.clearTimeout(restartTimerRef.current);
      restartTimerRef.current = null;
    }
  };

  const startListeningIfIdle = () => {
    const control = voiceControlRef.current;
    if (control?.supported && !control.listening) {
      control.start();
    }
  };

  // Global ⌥Space hotkey toggles Skydive Desktop Control Mode (with
  // backwards-compatible support for `toggle_handsfree`).
  useEffect(() => {
    return onVoiceHotkey((action) => {
      if (action === 'toggle_control_mode') {
        setControlMode((prev) => !prev);
      } else if (action === 'toggle_handsfree') {
        setHandsFree((prev) => !prev);
      }
    });
  }, []);

  const prevControlModeRef = useRef(false);

  // Enter/exit Skydive-style floating Control Mode: hides the main window,
  // shows the interactive top capsule, enables hands-free voice, and warms up
  // local-vla (Dexter-1) in the background if stopped.
  useEffect(() => {
    const wasControlMode = prevControlModeRef.current;
    prevControlModeRef.current = isControlMode;
    let cancelled = false;
    if (isControlMode) {
      enterControlMode(true);
      setHandsFree(true);
      void (async () => {
        try {
          const status = await api.infraStatus();
          const vla = status.workers.find((w) => w.id === 'local-vla');
          if (!cancelled && vla && vla.state === 'stopped') {
            setVlaWarmupStatus('Starting Dexter-1…');
            await api.startInfraWorker('local-vla');
            if (!cancelled) setVlaWarmupStatus('');
          }
        } catch {
          if (!cancelled) setVlaWarmupStatus('');
        }
      })();
    } else if (wasControlMode) {
      setVlaWarmupStatus('');
      setHandsFree(false);
      voiceControlRef.current?.stop();
      exitControlMode();
    }
    return () => {
      cancelled = true;
    };
  }, [isControlMode]);

  // Interactive events from the native floating Control Bar (Enter submit,
  // Stop button, Mic toggle, Return to main window).
  useEffect(() => {
    return onControlBarEvent((event: ControlBarEvent) => {
      switch (event.type) {
        case 'control_submit': {
          const text = event.text.trim();
          if (!text) return;
          clearAutoSendTimer();
          clearRestartTimer();
          voiceControlRef.current?.stop();
          pendingSendRef.current = null;
          inputDirtyRef.current = false;
          setInput('');
          // Control Mode is decoupled from the coding chat: never call /runs.
          void submitDirectComputer(text);
          break;
        }
        case 'control_stop':
          clearAutoSendTimer();
          pendingSendRef.current = null;
          if (directSessionRef.current.active) {
            void stopDirectComputer();
          } else {
            onStop();
            void api
              .computerKill()
              .then(() => window.setTimeout(() => void api.computerResume().catch(() => {}), 350))
              .catch(() => {});
          }
          break;
        case 'control_mic_toggle':
          setHandsFree((prev) => !prev);
          break;
        case 'control_exit':
          setControlMode(false);
          break;
      }
    });
  }, [onStop]);

  // Start listening on enable; stop + hide HUD (unless in Control Mode) on disable.
  useEffect(() => {
    if (handsFree) {
      clearRestartTimer();
      startListeningIfIdle();
    } else {
      clearAutoSendTimer();
      clearRestartTimer();
      if (pendingSendRef.current != null) {
        setInput(pendingSendRef.current);
        pendingSendRef.current = null;
      }
      voiceControlRef.current?.stop();
      if (!controlModeRef.current) {
        sendVoiceHud({ visible: false, state: 'idle', text: '', statusText: '', listening: false });
      }
    }
  }, [handsFree]);

  // Keep listening continuously: when a segment ends (SFSpeechRecognizer ~50s
  // cap, auto-send reset, or a final result) restart after a short settle
  // while hands-free is on — including while streaming so the user can steer
  // mid-run by voice!
  useEffect(() => {
    if (!handsFree) return;
    if (voiceListening) {
      clearRestartTimer();
      return;
    }
    clearRestartTimer();
    restartTimerRef.current = window.setTimeout(() => {
      restartTimerRef.current = null;
      if (!handsFreeRef.current) return;
      startListeningIfIdle();
    }, 350);
    return clearRestartTimer;
  }, [handsFree, voiceListening]);

  // Silence auto-send (1500ms). Stop the active SFSpeechRecognizer session
  // right before submitting so the next utterance starts a fresh recognition
  // task and never repeats already-sent words. While streaming, sends a live
  // HITL steer directly into the active run!
  useEffect(() => {
    if (!handsFree) return;
    const text = input.trim();
    if (!text) {
      clearAutoSendTimer();
      return;
    }
    if (!inputDirtyRef.current) return;
    clearAutoSendTimer();
    autoSendTimerRef.current = window.setTimeout(() => {
      autoSendTimerRef.current = null;
      if (!handsFreeRef.current) return;
      const pending = inputRefLatest.current.trim();
      if (!pending) return;
      voiceControlRef.current?.stop();
      pendingSendRef.current = null;
      inputDirtyRef.current = false;
      if (controlModeRef.current) {
        // Control Mode voice goes straight to the autonomous computer session.
        void submitDirectComputer(pending);
        return;
      }
      submitRef.current(pending);
      sendVoiceHud({
        visible: controlModeRef.current || handsFreeRef.current,
        state: 'working',
        text: '',
        statusText: streamingRef.current ? `Steered: ${pending}` : pending,
        listening: false,
        clearInput: true,
      });
    }, 1500);
    return clearAutoSendTimer;
  }, [input, handsFree, voiceListening, streaming]);

  // Once a queued prompt can be sent (reply finished), send it right away.
  useEffect(() => {
    if ((!handsFree && !isControlMode) || streaming) return;
    const queued = pendingSendRef.current;
    if (queued) {
      voiceControlRef.current?.stop();
      pendingSendRef.current = null;
      inputDirtyRef.current = false;
      if (controlModeRef.current) void submitDirectComputer(queued);
      else submitRef.current(queued);
    }
  }, [handsFree, isControlMode, streaming]);

  // Derive a concise live status label for the lower Control Bar pill.
  const activeStepLabel = useMemo(() => {
    if (isControlMode) {
      if (directStatusText) return directStatusText;
      if (directNotice) return directNotice;
      if (directBusy) return 'Starting…';
      const snap = directSessionRef.current.session;
      if (directSessionRef.current.active || snap) {
        const m = snap?.metrics;
        const state = snap?.state;
        if (state === 'completed') return 'Completed';
        if (state === 'failed') {
          return snap?.detail ? `Failed: ${snap.detail}` : 'Failed';
        }
        if (state === 'stopped') {
          return snap?.detail ? `Stopped: ${snap.detail}` : 'Stopped';
        }
        if (directSessionRef.current.active) {
          const actions = m?.actions_executed ?? 0;
          const latency = Math.round(m?.avg_perception_ms ?? m?.avg_policy_ms ?? 0);
          const parts = [`Running`, `${actions} actions`, `${latency}ms`];
          const detail = snap?.detail?.trim();
          if (detail) parts.push(detail);
          return parts.join(' · ');
        }
      }
      return '';
    }
    if (steerNotice) return steerNotice;
    if (vlaWarmupStatus) return vlaWarmupStatus;
    if (!streaming) return '';
    const runningTool = [...liveState.workItems]
      .reverse()
      .find((item) => item.status === 'running');
    if (runningTool) {
      const name = runningTool.name;
      if (name === 'desktop_vla_task') {
        const instr =
          runningTool.args && typeof runningTool.args === 'object'
            ? (runningTool.args as { instruction?: unknown }).instruction
            : undefined;
        return typeof instr === 'string' && instr.trim()
          ? instr.trim()
          : 'Controlling desktop with Dexter-1…';
      }
      if (name === 'desktop_session_task') {
        const rawArgs = runningTool.args;
        let goal: unknown;
        if (typeof rawArgs === 'string') {
          try {
            goal = (JSON.parse(rawArgs) as { goal?: unknown }).goal;
          } catch {
            goal = undefined;
          }
        } else if (rawArgs && typeof rawArgs === 'object') {
          goal = (rawArgs as { goal?: unknown }).goal;
        }
        return typeof goal === 'string' && goal.trim()
          ? goal.trim()
          : 'Running desktop session…';
      }
      return `Running ${name}…`;
    }
    return 'Working…';
  }, [
    isControlMode,
    directStatusText,
    directNotice,
    directBusy,
    directSession,
    steerNotice,
    vlaWarmupStatus,
    streaming,
    liveState.workItems,
  ]);

  // Continuous HUD / Control Bar sync.
  useEffect(() => {
    if (!handsFree && !isControlMode) return;
    const partial = input.trim();
    const directActive = isControlMode && (directSession.active || directBusy);
    if (isControlMode ? directActive : streaming) {
      sendVoiceHud({
        visible: true,
        state: 'working',
        text: partial,
        statusText: activeStepLabel || 'Working…',
        listening: voiceListening,
      });
      return;
    }
    const state: VoiceHudState = voiceListening ? 'listening' : 'idle';
    sendVoiceHud({
      visible: true,
      state,
      text: partial,
      statusText: activeStepLabel,
      listening: voiceListening,
      clearInput: !partial,
    });
  }, [
    handsFree,
    isControlMode,
    directSession,
    directBusy,
    voiceListening,
    input,
    streaming,
    activeStepLabel,
  ]);

  const handleVoiceControl = (control: VoiceInputControl) => {
    voiceControlRef.current = control;
  };
  const handleVoiceListeningChange = (listening: boolean) => {
    setVoiceListening(listening);
  };
  // Voice transcript updates replace the composer text; mark the input dirty
  // so the debounce only arms on real speech, not on sent/cleared prompts.
  const handleVoiceText = (text: string) => {
    const clean = text.trim();
    if (!clean) return;
    inputDirtyRef.current = true;
    pendingSendRef.current = null;
    setInput(clean);
  };

  const composer = (
    <PillComposer
      value={input}
      onChange={setInput}
      onSubmit={() => submit()}
      onStop={onStop}
      isStreaming={isStreaming}
      modelConfig={modelConfig}
      onModelConfigChange={onModelConfigChange}
      onManageModels={onManageModels}
      sandboxMode={sandboxMode}
      onSandboxModeChange={onSandboxModeChange}
      activeWorkspace={activeWorkspace}
      gitBranch={gitBranch}
      liveState={liveState}
      lastTokensPerSec={lastTokensPerSec}
      context={history?.context ?? null}
      usage={history?.usage ?? null}
      activeRunId={effectiveRunId}
      onCompacted={handleCompacted}
      bots={bots}
      pendingImages={pendingImages}
      onAddImages={addImageFiles}
      onRemoveImage={removePendingImage}
      onCompactNow={compactNow}
      onPickSlashCommand={pickSlashCommand}
      skills={skills ?? []}
      taRef={inputRef}
      handsFree={handsFree}
      onHandsFreeChange={setHandsFree}
      onVoiceControl={handleVoiceControl}
      onVoiceListeningChange={handleVoiceListeningChange}
      onVoiceText={handleVoiceText}
    />
  );

  if (!activeRunId) {
    const welcomeWs = basename(activeWorkspace);
    return (
      <div className="zf-main">
        <div className="zf-topbar">
          <div style={{ display: 'flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
            <button
              type="button"
              className="zf-icon-btn zf-mobile-only"
              onClick={onOpenMobileMenu}
              title="Conversations"
              aria-label="Open conversations"
            >
              <Menu size={18} />
            </button>
            <span style={{ color: 'var(--text-muted)', fontSize: 12.5, whiteSpace: 'nowrap' }}>
              {welcomeWs || 'workspace'} /
            </span>
            <span className="zf-topbar-title">New Conversation</span>
          </div>
          <div className="zf-topbar-actions">
            <button
              type="button"
              className={`zf-icon-btn${rightOpen ? ' active' : ''}`}
              onClick={onToggleRight}
              title="Toggle right panel"
              aria-label="Toggle right panel"
              style={{ position: 'relative' }}
            >
              <PanelRight size={16} />
              {pendingApprovals > 0 && (
                <span
                  style={{
                    position: 'absolute',
                    top: -3,
                    right: -3,
                    minWidth: 15,
                    height: 15,
                    padding: '0 4px',
                    borderRadius: 999,
                    background: '#ef4444',
                    color: '#fff',
                    fontSize: 9.5,
                    fontWeight: 700,
                    display: 'grid',
                    placeItems: 'center',
                  }}
                >
                  {pendingApprovals}
                </span>
              )}
            </button>
          </div>
        </div>
        <div className="zf-chat-scroll" style={{ display: 'flex', flexDirection: 'column' }}>
          <div
            style={{
              flex: 1,
              display: 'flex',
              flexDirection: 'column',
              alignItems: 'center',
              justifyContent: 'center',
              gap: 18,
              padding: '24px 0 12px',
              textAlign: 'center',
            }}
          >
            <div
              style={{
                width: 54,
                height: 54,
                borderRadius: 16,
                background: 'var(--accent)',
                color: 'var(--accent-contrast)',
                display: 'grid',
                placeItems: 'center',
                fontSize: 24,
                fontWeight: 700,
                boxShadow: 'var(--shadow-soft)',
              }}
            >
              Z
            </div>
            <h1 style={{ margin: 0, fontSize: 26, fontWeight: 650, letterSpacing: '-0.01em' }}>
              What can ZenForge help you build?
            </h1>
            <div
              style={{
                display: 'flex',
                flexWrap: 'wrap',
                justifyContent: 'center',
                gap: 8,
                maxWidth: 620,
              }}
            >
              {SUGGESTIONS.map((suggestion) => (
                <button
                  key={suggestion}
                  type="button"
                  onClick={() => setInput(suggestion)}
                  style={{
                    padding: '7px 13px',
                    borderRadius: 999,
                    border: '1px solid var(--border-color)',
                    background: 'var(--surface-bg)',
                    color: 'var(--text-secondary)',
                    fontSize: 12.5,
                    transition: 'background 120ms ease, border-color 120ms ease',
                  }}
                  onMouseEnter={(e) => {
                    e.currentTarget.style.background = 'var(--surface-hover)';
                    e.currentTarget.style.borderColor = 'var(--accent)';
                  }}
                  onMouseLeave={(e) => {
                    e.currentTarget.style.background = 'var(--surface-bg)';
                    e.currentTarget.style.borderColor = 'var(--border-color)';
                  }}
                >
                  {suggestion}
                </button>
              ))}
            </div>
          </div>
          {composer}
        </div>
      </div>
    );
  }

  const title = activeRun?.title || history?.title || activeRunId;
  const status = streaming ? 'running' : (activeRun?.status ?? history?.status ?? 'idle');
  const workspaceLabel = basename(activeRun?.workspace || history?.workspace || activeWorkspace);

  return (
    <div className="zf-main">
      <div className="zf-topbar">
        <div style={{ display: 'flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
          <button
            type="button"
            className="zf-icon-btn zf-mobile-only"
            onClick={onOpenMobileMenu}
            title="Conversations"
            aria-label="Open conversations"
          >
            <Menu size={18} />
          </button>
          <span style={{ color: 'var(--text-muted)', fontSize: 12.5, whiteSpace: 'nowrap' }}>
            {workspaceLabel || 'workspace'} /
          </span>
          <span className="zf-topbar-title" title={title}>
            {title}
          </span>
          <span
            style={{
              display: 'inline-flex',
              alignItems: 'center',
              gap: 5,
              padding: '2px 8px',
              borderRadius: 999,
              fontSize: 11,
              fontWeight: 550,
              background: streaming ? 'var(--accent-soft)' : 'var(--surface-bg)',
              color: streaming ? 'var(--accent)' : 'var(--text-muted)',
              whiteSpace: 'nowrap',
              flexShrink: 0,
            }}
          >
            {streaming && (
              <span
                style={{
                  width: 6,
                  height: 6,
                  borderRadius: '50%',
                  background: 'var(--accent)',
                  animation: 'zf-pulse 1.2s ease-in-out infinite',
                }}
              />
            )}
            {status}
          </span>
        </div>

        <div className="zf-topbar-actions">
          {canSaveAsBot && (
            <button
              type="button"
              className="zf-icon-btn zf-save-as-bot-btn"
              onClick={onSaveAsBot}
              disabled={savingAsBot}
              title="Save this conversation as a Bot routine"
              aria-label="Save as Bot"
            >
              {savingAsBot ? <Loader2 size={15} style={spinStyle} /> : <Sparkles size={15} />}
              <span className="zf-save-as-bot-label">Save as Bot</span>
            </button>
          )}
          <button
            type="button"
            className={`zf-icon-btn${rightOpen ? ' active' : ''}`}
            onClick={onToggleRight}
            title="Toggle right panel"
            aria-label="Toggle right panel"
            style={{ position: 'relative' }}
          >
            <PanelRight size={16} />
            {pendingApprovals > 0 && (
              <span
                style={{
                  position: 'absolute',
                  top: -3,
                  right: -3,
                  minWidth: 15,
                  height: 15,
                  padding: '0 4px',
                  borderRadius: 999,
                  background: '#ef4444',
                  color: '#fff',
                  fontSize: 9.5,
                  fontWeight: 700,
                  display: 'grid',
                  placeItems: 'center',
                  lineHeight: 1,
                }}
              >
                {pendingApprovals > 9 ? '9+' : pendingApprovals}
              </span>
            )}
          </button>
        </div>
      </div>

      <div className="zf-chat-scroll" ref={scrollRef} onScroll={handleScroll}>
        <div className="zf-chat-column">
          {historyLoading && !history && (
            <div style={{ fontSize: 12.5, color: 'var(--text-muted)', textAlign: 'center', padding: '12px 0' }}>
              Loading conversation…
            </div>
          )}
          <Transcript
            history={history}
            liveState={liveState}
            isStreaming={isStreaming}
            onInspectAgent={onInspectAgent}
            onInspectDesktop={onInspectDesktop}
            onOpenPreview={onOpenPreview}
          />
          <div className="zf-chat-sentinel" aria-hidden />
        </div>
      </div>

      {showJumpBottom && (
        <div className="zf-jump-bottom-wrap">
          <button
            type="button"
            className="zf-jump-bottom"
            onClick={jumpToBottom}
            title="Jump to latest"
            aria-label="Jump to latest"
          >
            <ArrowDown size={13} />
            Jump to latest
          </button>
        </div>
      )}

      {composer}
    </div>
  );
}

export default ChatView;
