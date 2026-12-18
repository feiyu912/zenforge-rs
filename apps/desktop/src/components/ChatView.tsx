import { useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowDown,
  Bot as BotIcon,
  Brain,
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
} from 'lucide-react';
import { Markdown } from './Markdown';
import { VoiceButton } from './VoiceButton';
import { displayHandle, liveStatusLabel, liveStatusOf } from './botUtils';
import {
  api,
  effortLabel,
  modelProfileLabel,
  type BotInfo,
  type ContextBreakdown,
  type HistoryEvent,
  type HistoryToolStep,
  type HistoryTurn,
  type LiveRunState,
  type ModelConfig,
  type ModelProfile,
  type RunSummary,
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
  onSubmit: (prompt: string) => void;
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
}

const REASONING_LEVELS = ['off', 'auto', 'low', 'medium', 'high', 'xhigh', 'max'] as const;
const SANDBOX_MODES: SandboxMode[] = ['default', 'read-only', 'workspace-write', 'full-access'];

const SLASH_COMMANDS: Array<{ cmd: string; desc: string }> = [
  { cmd: '/new', desc: 'Start a new conversation' },
  { cmd: '/compact', desc: 'Compress the context window' },
  { cmd: '/web', desc: 'Enable web search for this prompt' },
  { cmd: '/team', desc: 'Run with a multi-agent team' },
  { cmd: '/desktop', desc: 'Use macOS computer-use tools' },
  { cmd: '/settings', desc: 'Open settings' },
  { cmd: '/clear', desc: 'Clear the input' },
];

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
  activeRunId,
  onCompacted,
}: {
  context: ContextBreakdown;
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

          <div style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
            {formatTokens(used)} / {formatTokens(limit)} tokens used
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
  const matches = Array.from(text.matchAll(/\/artifacts\/[A-Za-z0-9._-]+/g)).map((m) => m[0]);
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
}: {
  item: WorkItem;
  onInspectAgent?: (info: InspectAgentInfo) => void;
  onInspectDesktop?: () => void;
}) {
  const [open, setOpen] = useState(false);
  const output = item.output ?? '';
  const hasDiff = isDiffText(output);
  const kind = toolCardKind(item.name);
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
    </div>
  );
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
}: {
  step: HistoryToolStep;
  onInspectAgent?: (info: InspectAgentInfo) => void;
  onInspectDesktop?: () => void;
}) {
  const [open, setOpen] = useState(false);
  const output = step.output ?? '';
  const hasDiff = isDiffText(output);
  const kind = toolCardKind(step.name);
  const desktop = isDesktopTool(step.name);
  const status: NormalizedStatus = step.is_error ? 'error' : 'done';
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
    </div>
  );
}

function StreamingBody({
  liveState,
  onInspectAgent,
  onInspectDesktop,
}: {
  liveState: LiveRunState;
  onInspectAgent?: (info: InspectAgentInfo) => void;
  onInspectDesktop?: () => void;
}) {
  const liveText = liveState.streamingText;
  return (
    <>
      {liveState.thinking && <ThinkingBlock text={liveState.thinking} active={liveState.isThinking} />}
      {liveState.workItems.length > 0 && (
        <div className="zf-work">
          {liveState.workItems.map((item) => (
            <ToolCard
              key={item.id}
              item={item}
              onInspectAgent={onInspectAgent}
              onInspectDesktop={onInspectDesktop}
            />
          ))}
        </div>
      )}
      {liveText && <Markdown content={liveText} />}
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
}: {
  turn: HistoryTurn;
  liveState: LiveRunState;
  streaming: boolean;
  onInspectAgent?: (info: InspectAgentInfo) => void;
  onInspectDesktop?: () => void;
}) {
  const steps = turn.steps ?? [];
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
            {steps.map((step) => (
              <HistoryStepCard
                key={step.id || `${step.name}-${step.output ?? ''}`}
                step={step}
                onInspectAgent={onInspectAgent}
                onInspectDesktop={onInspectDesktop}
              />
            ))}
          </div>
        )}
        {hasLive && (
          <StreamingBody
            liveState={liveState}
            onInspectAgent={onInspectAgent}
            onInspectDesktop={onInspectDesktop}
          />
        )}
        {turn.answer && <Markdown content={turn.answer} />}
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
}: {
  history: HistoryEvent | null;
  liveState: LiveRunState;
  isStreaming: boolean;
  onInspectAgent?: (info: InspectAgentInfo) => void;
  onInspectDesktop?: () => void;
}) {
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
                  {turn.user}
                </div>
              </div>
              <HistoryTurnBlock
                turn={turn}
                liveState={liveState}
                streaming={isActiveTurn}
                onInspectAgent={onInspectAgent}
                onInspectDesktop={onInspectDesktop}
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
              />
            </div>
          </div>
        )}
        {bannerError && <RunErrorBanner message={bannerError} />}
      </>
    );
  }

  return (
    <LegacyTranscript
      history={history}
      liveState={liveState}
      isStreaming={isStreaming}
      onInspectAgent={onInspectAgent}
      onInspectDesktop={onInspectDesktop}
    />
  );
}

function LegacyTranscript({
  history,
  liveState,
  isStreaming,
  onInspectAgent,
  onInspectDesktop,
}: {
  history: HistoryEvent | null;
  liveState: LiveRunState;
  isStreaming: boolean;
  onInspectAgent?: (info: InspectAgentInfo) => void;
  onInspectDesktop?: () => void;
}) {
  const messages = history?.messages ?? [];
  const lastMessage = messages.length > 0 ? messages[messages.length - 1] : null;
  const liveText = liveState.streamingText;
  const liveThinking = liveState.thinking;
  const liveWork = liveState.workItems;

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
                  {liveWork.map((item) => (
                    <ToolCard
                      key={item.id}
                      item={item}
                      onInspectAgent={onInspectAgent}
                      onInspectDesktop={onInspectDesktop}
                    />
                  ))}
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
                {liveWork.map((item) => (
                  <ToolCard
                    key={item.id}
                    item={item}
                    onInspectAgent={onInspectAgent}
                    onInspectDesktop={onInspectDesktop}
                  />
                ))}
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
  activeRunId,
  onCompacted,
  bots,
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
  activeRunId: string | null;
  onCompacted: (history: HistoryEvent | null) => void;
  bots: BotInfo[];
}) {
  const taRef = useRef<HTMLTextAreaElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const sandboxRef = useRef<HTMLDivElement>(null);
  const [modelOpen, setModelOpen] = useState(false);
  const [effortOpen, setEffortOpen] = useState(false);
  const [sandboxOpen, setSandboxOpen] = useState(false);
  const [slashOpen, setSlashOpen] = useState(false);
  const [slashIndex, setSlashIndex] = useState(0);
  const [mentionQuery, setMentionQuery] = useState<string | null>(null);
  const [mentionStart, setMentionStart] = useState(-1);
  const [mentionIndex, setMentionIndex] = useState(0);

  const showSlash = slashOpen && value.startsWith('/') && !value.includes('\n') && !value.includes(' ');
  const slashQuery = showSlash ? value.slice(1).toLowerCase() : '';
  const filteredCommands = showSlash
    ? SLASH_COMMANDS.filter((c) => c.cmd.slice(1).startsWith(slashQuery))
    : [];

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
    if (showSlash && filteredCommands.length > 0) {
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        setSlashIndex((i) => (i + 1) % filteredCommands.length);
        return;
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault();
        setSlashIndex((i) => (i - 1 + filteredCommands.length) % filteredCommands.length);
        return;
      }
      if (e.key === 'Enter' && !e.shiftKey) {
        e.preventDefault();
        const picked = filteredCommands[Math.min(slashIndex, filteredCommands.length - 1)];
        onChange(`${picked.cmd} `);
        setSlashOpen(false);
        return;
      }
      if (e.key === 'Escape') {
        setSlashOpen(false);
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
        <div style={{ position: 'relative' }}>
          {showSlash && filteredCommands.length > 0 && (
            <div
              style={{
                position: 'absolute',
                zIndex: 50,
                left: 12,
                bottom: 'calc(100% + 8px)',
                minWidth: 260,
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
              {filteredCommands.map((c, i) => (
                <button
                  key={c.cmd}
                  type="button"
                  onMouseEnter={() => setSlashIndex(i)}
                  onClick={() => {
                    onChange(`${c.cmd} `);
                    setSlashOpen(false);
                    taRef.current?.focus();
                  }}
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    gap: 14,
                    textAlign: 'left',
                    padding: '6px 9px',
                    borderRadius: 8,
                    background: i === slashIndex ? 'var(--surface-active)' : undefined,
                    fontSize: 12.5,
                  }}
                >
                  <span style={{ fontWeight: 600, color: 'var(--text-primary)' }}>{c.cmd}</span>
                  <span style={{ color: 'var(--text-muted)', fontSize: 11.5 }}>{c.desc}</span>
                </button>
              ))}
            </div>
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

          <div className="zf-composer" style={{ flexDirection: 'column', alignItems: 'stretch', borderRadius: 22, padding: '10px 12px 8px' }}>
            <textarea
              ref={taRef}
              value={value}
              rows={1}
              placeholder="Ask ZenForge to build, code, or explain anything…"
              onChange={(e) => {
                const next = e.target.value;
                onChange(next);
                if (next.startsWith('/') && !next.includes(' ')) {
                  setSlashOpen(true);
                  setSlashIndex(0);
                } else {
                  setSlashOpen(false);
                }
                syncMention(next, e.target.selectionStart ?? next.length);
              }}
              onKeyDown={handleKeyDown}
            />

            <div
              style={{
                display: 'flex',
                alignItems: 'center',
                gap: 6,
                flexWrap: 'wrap',
                paddingTop: 6,
                borderTop: '1px solid var(--border-color)',
              }}
            >
              <div ref={popRef} style={{ display: 'flex', alignItems: 'center', gap: 4 }}>
                <div style={{ position: 'relative' }}>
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
                  }}
                  title="Model"
                >
                  <span style={{ fontWeight: 600 }}>{activeLabel}</span>
                  {activeProfileObj && (
                    <span
                      style={{
                        fontSize: 10,
                        textTransform: 'uppercase',
                        letterSpacing: '0.03em',
                        color: 'var(--text-muted)',
                      }}
                    >
                      {activeProfileObj.provider}
                    </span>
                  )}
                  <ChevronDown size={12} />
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

              <div style={{ flex: 1 }} />

              <VoiceButton
                onPartial={(text) => {
                  const clean = text.trim();
                  if (!clean) return;
                  onChange(clean);
                }}
                onFinal={(text) => {
                  const clean = text.trim();
                  if (!clean) return;
                  onChange(clean);
                }}
              />

              {isStreaming ? (
                <button type="button" className="zf-send-btn" onClick={onStop} title="Stop" aria-label="Stop">
                  <Square size={14} fill="currentColor" />
                </button>
              ) : (
                <button
                  type="button"
                  className="zf-send-btn"
                  onClick={onSubmit}
                  disabled={!value.trim()}
                  title="Send"
                  aria-label="Send"
                >
                  <Send size={15} />
                </button>
              )}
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
  } = props;

  const [input, setInput] = useState('');
  const scrollRef = useRef<HTMLDivElement>(null);
  const stickToBottomRef = useRef(true);
  const [showJumpBottom, setShowJumpBottom] = useState(false);
  const [bots, setBots] = useState<BotInfo[]>([]);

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

  const submit = () => {
    const raw = input.trim();
    if (!raw || isStreaming) return;
    let prompt = raw;
    if (raw.startsWith('/')) {
      const [cmd, ...rest] = raw.split(/\s+/);
      const args = rest.join(' ').trim();
      switch (cmd) {
        case '/new':
          onNewConversation();
          setInput('');
          return;
        case '/compact':
          setInput('');
          if (activeRunId) {
            void api
              .compactRun(activeRunId)
              .then(async (result) => {
                if (!result.compacted) return;
                const nextHistory = await api.runHistory(activeRunId).catch(() => null);
                if (nextHistory) onHistoryUpdated?.(nextHistory);
              })
              .catch(() => {});
          }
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
    stickToBottomRef.current = true;
    setShowJumpBottom(false);
    onSubmit(prompt);
    setInput('');
  };

  const composer = (
    <PillComposer
      value={input}
      onChange={setInput}
      onSubmit={submit}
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
      activeRunId={activeRunId}
      onCompacted={handleCompacted}
      bots={bots}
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
  const streaming = isStreaming || liveState.isStreaming;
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
