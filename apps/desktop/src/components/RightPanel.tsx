import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties } from 'react';
import {
  Bot,
  Camera,
  FileText,
  GitBranch,
  Image as ImageIcon,
  RefreshCw,
  Send,
  ShieldAlert,
  ShieldCheck,
  Sparkles,
  Square,
  X,
} from 'lucide-react';
import { api, type ApprovalItem, type ArtifactInfo, type ComputerCapabilities, type ComputerConfig, type ComputerMode, type ComputerSessionSnapshot, type ComputerSessionStatus, type ComputerStatus, type HistoryEvent, type SubagentRunSummary, type WorkspaceDiff } from '../api';
import { Markdown } from './Markdown';
import { PreviewPane } from './PreviewPane';
import { InfraPanel } from './InfraPanel';

export type RightTab = 'changes' | 'preview' | 'approvals' | 'artifacts' | 'desktop' | 'agents';

/** Subagent the user asked to inspect from a ChatView card. When it carries
 * an inline prompt/output preview but no `runId`, the Agents tab renders the
 * preview instead of loading a persisted transcript. */
export interface InspectedAgent {
  runId?: string;
  role: string;
  title?: string;
  prompt?: string;
  output?: string;
}

const spinStyle = { animation: 'zf-spin 1s linear infinite' } as const;

type BadgeTone = 'ok' | 'warn' | 'busy' | 'idle';

function badgeStyle(tone: BadgeTone): CSSProperties {
  const tones: Record<BadgeTone, { color: string; border: string; bg: string }> = {
    ok: { color: 'var(--diff-add-text)', border: 'var(--diff-add-text)', bg: 'transparent' },
    warn: { color: 'var(--diff-del-text)', border: 'var(--diff-del-text)', bg: 'transparent' },
    busy: { color: 'var(--text-primary)', border: 'var(--border-color)', bg: 'var(--surface-active)' },
    idle: { color: 'var(--text-muted)', border: 'var(--border-color)', bg: 'transparent' },
  };
  const t = tones[tone];
  return {
    display: 'inline-flex',
    alignItems: 'center',
    gap: 4,
    padding: '2px 7px',
    borderRadius: 999,
    border: `1px solid ${t.border}`,
    background: t.bg,
    color: t.color,
    fontSize: 11,
    fontWeight: 600,
    whiteSpace: 'nowrap',
  };
}

/** Whether the UI is running inside the native macOS WKWebView shell, where
 * the global double-Esc kill-switch monitor is installed. */
function whichIsMacShell(): boolean {
  if (typeof navigator === 'undefined') return false;
  const ua = navigator.userAgent || '';
  return /Macintosh|Mac OS X/i.test(ua) && !/Electron/i.test(ua);
}

interface Props {
  activeTab: RightTab;
  onTabChange: (tab: RightTab) => void;
  approvals: ApprovalItem[];
  onResolveApproval: (id: string, decision: 'approved' | 'denied') => void | Promise<void>;
  onUnreadArtifacts?: () => void;
  /** Closes the panel (used by the mobile overlay close button). */
  onClose?: () => void;
  /** Parent conversation whose persistent subagents are listed in Agents. */
  activeRunId?: string | null;
  /** Subagent the user clicked in ChatView to inspect. */
  inspectedAgent?: InspectedAgent | null;
  /** URL loaded in the live Preview tab. */
  previewUrl?: string | null;
  onPreviewUrlChange?: (url: string) => void;
  detectedPreviewUrls?: string[];
  /** Launches Skydive-style floating desktop Control Mode. */
  onLaunchControlMode?: () => void;
}

/** One row of the Agents list: a persisted child run, or an inline preview
 * surfaced from ChatView (no `runId` means inline preview only). */
interface AgentRow {
  key: string;
  runId?: string;
  role: string;
  kind?: string;
  title?: string;
  status?: string;
  turnCount?: number;
  inlinePrompt?: string;
  inlineOutput?: string;
}

function statusColor(status?: string | null): string {
  switch ((status ?? '').toLowerCase()) {
    case 'completed':
    case 'succeeded':
      return 'var(--diff-add-text)';
    case 'failed':
    case 'interrupted':
      return 'var(--diff-del-text)';
    case 'running':
      return 'var(--accent)';
    default:
      return 'var(--text-muted)';
  }
}

/** Renders a persisted child run's transcript turns with Markdown, reusing the
 * `/runs/{id}/history` shape: each turn has its user prompt, thinking, tool
 * steps, and final answer. */
function AgentTranscript({ history }: { history: HistoryEvent }) {
  const turns = history.turns ?? [];
  if (turns.length === 0) {
    const messages = history.messages ?? [];
    if (messages.length === 0) {
      return (
        <div style={{ fontSize: 12.5, color: 'var(--text-muted)', padding: '6px 2px' }}>
          This subagent has no recorded messages yet.
        </div>
      );
    }
    return (
      <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
        {messages.map((msg, i) => (
          <div key={`m-${i}`} style={{ fontSize: 12.5 }}>
            <div style={{ fontSize: 10.5, fontWeight: 600, color: 'var(--text-muted)', textTransform: 'uppercase', letterSpacing: '0.05em', marginBottom: 3 }}>
              {msg.role}
            </div>
            {msg.role === 'assistant' ? (
              <Markdown content={msg.content} />
            ) : (
              <div style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere', color: 'var(--text-primary)' }}>
                {msg.content}
              </div>
            )}
          </div>
        ))}
      </div>
    );
  }
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
      {turns.map((turn, i) => (
        <div key={`t-${i}`} style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
          <div
            style={{
              alignSelf: 'flex-end',
              maxWidth: '92%',
              padding: '6px 10px',
              borderRadius: 12,
              background: 'var(--surface-bg)',
              border: '1px solid var(--border-color)',
              fontSize: 12,
              whiteSpace: 'pre-wrap',
              overflowWrap: 'anywhere',
            }}
          >
            {turn.user}
          </div>
          {(turn.thinking || (turn.steps ?? []).length > 0 || turn.answer) && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
              {(turn.steps ?? []).map((step) => (
                <div
                  key={step.id || `${step.name}-${step.output ?? ''}`}
                  style={{
                    border: '1px solid var(--border-color)',
                    borderRadius: 8,
                    padding: '5px 8px',
                    fontSize: 11.5,
                    background: step.is_error ? 'rgba(239, 68, 68, 0.06)' : 'transparent',
                  }}
                >
                  <div style={{ fontWeight: 600, color: step.is_error ? 'var(--diff-del-text)' : 'var(--text-secondary)' }}>
                    {step.name}
                  </div>
                  {step.output && (
                    <pre style={{ margin: '3px 0 0', whiteSpace: 'pre-wrap', overflowWrap: 'anywhere', fontSize: 11, color: 'var(--text-muted)' }}>
                      {step.output}
                    </pre>
                  )}
                </div>
              ))}
              {turn.answer && <Markdown content={turn.answer} />}
            </div>
          )}
        </div>
      ))}
    </div>
  );
}

/** `Agents` tab: lists persistent subagents of the active conversation and
 * lets the user read a selected subagent's full transcript and continue it
 * with a direct follow-up message. */

/** Lowercased, whitespace-collapsed text used to compare an inspected card
 * against the server's persisted subagent rows. */
function normalizeAgentText(text?: string | null): string {
  return (text ?? '').replace(/\s+/g, ' ').trim().toLowerCase();
}

/** Minimum leading characters that must agree between a card's prompt/title
 * and a persisted child's title to treat them as the same task. */
const AGENT_MATCH_PREFIX = 20;

function agentTextMatches(cardText: string | undefined, title: string): boolean {
  const a = normalizeAgentText(cardText);
  if (!a || !title) return false;
  if (a === title) return true;
  const shared = Math.min(a.length, title.length);
  if (shared < AGENT_MATCH_PREFIX) return false;
  const prefixLength = Math.min(AGENT_MATCH_PREFIX, shared);
  return a.slice(0, prefixLength) === title.slice(0, prefixLength);
}

/** Finds the persisted child run an inline card looks at: same `role`
 * (case-insensitive) and a matching prompt/title prefix. When the card has no
 * prompt text of its own, falls back to a running (else the most recently
 * updated) child with the same role. */
function matchInspectedAgent(
  inspected: InspectedAgent,
  subagents: SubagentRunSummary[],
): SubagentRunSummary | null {
  const role = normalizeAgentText(inspected.role);
  const candidates = subagents.filter((s) => normalizeAgentText(s.role) === role);
  if (candidates.length === 0) return null;
  const prompt = normalizeAgentText(inspected.prompt);
  const title = normalizeAgentText(inspected.title);
  const hasPromptText = prompt.length > 0 && prompt !== role;
  const hasTitleText = title.length > 0 && title !== role;
  const textMatches = candidates.filter((s) => {
    const childTitle = normalizeAgentText(s.title);
    return (
      (hasPromptText && agentTextMatches(inspected.prompt, childTitle)) ||
      (hasTitleText && agentTextMatches(inspected.title, childTitle))
    );
  });
  // A card that names its work item only matches a child whose title agrees;
  // a card with no text (just a role) may still adopt the role's live child.
  const pool = textMatches.length > 0 ? textMatches : hasPromptText || hasTitleText ? [] : candidates;
  if (pool.length === 0) return null;
  const ranked = [...pool].sort((a, b) => {
    const runningDiff =
      Number((b.status ?? '').toLowerCase() === 'running') -
      Number((a.status ?? '').toLowerCase() === 'running');
    if (runningDiff !== 0) return runningDiff;
    const timeA = a.updated_at ? Date.parse(a.updated_at) : 0;
    const timeB = b.updated_at ? Date.parse(b.updated_at) : 0;
    return (Number.isFinite(timeB) ? timeB : 0) - (Number.isFinite(timeA) ? timeA : 0);
  });
  return ranked[0] ?? null;
}

/** Poll cadence while a subagent is live or the inspected card is still
 * waiting for its persisted row to appear. */
const SUBAGENT_POLL_MS = 2000;

function AgentsTab({
  activeRunId,
  inspectedAgent,
}: {
  activeRunId?: string | null;
  inspectedAgent?: InspectedAgent | null;
}) {
  const [subagents, setSubagents] = useState<SubagentRunSummary[]>([]);
  const [listLoading, setListLoading] = useState(false);
  const [listError, setListError] = useState<string | null>(null);
  const [selectedId, setSelectedId] = useState<string | null>(null);

  const [transcript, setTranscript] = useState<HistoryEvent | null>(null);
  const [transcriptLoading, setTranscriptLoading] = useState(false);
  const [transcriptError, setTranscriptError] = useState<string | null>(null);

  const [followUp, setFollowUp] = useState('');
  const [sending, setSending] = useState(false);
  const [sendError, setSendError] = useState<string | null>(null);
  const [refreshKey, setRefreshKey] = useState(0);
  const scrollRef = useRef<HTMLDivElement>(null);

  const loadSubagents = useCallback(async () => {
    if (!activeRunId) {
      setSubagents([]);
      return;
    }
    setListLoading(true);
    setListError(null);
    try {
      const res = await api.runSubagents(activeRunId);
      setSubagents(res.subagents ?? []);
    } catch (err) {
      setListError(err instanceof Error ? err.message : String(err));
    } finally {
      setListLoading(false);
    }
  }, [activeRunId]);

  useEffect(() => {
    void loadSubagents();
  }, [loadSubagents, refreshKey]);

  // The persisted row an inline card (no run id yet) belongs to, if the
  // server already listed it. Prevents duplicating the preview beside it.
  const matchedSubagent = useMemo(
    () =>
      inspectedAgent && !inspectedAgent.runId
        ? matchInspectedAgent(inspectedAgent, subagents)
        : null,
    [inspectedAgent, subagents],
  );

  // Opening an agent from a ChatView card selects it (and switches the list
  // here to a persisted row when the card already carried its run id, or when
  // its persisted child is already listed).
  useEffect(() => {
    if (inspectedAgent?.runId) setSelectedId(inspectedAgent.runId);
    else if (inspectedAgent && !inspectedAgent.runId)
      setSelectedId(matchedSubagent?.run_id ?? null);
    // Only react to a new inspection target; a later match arrives via the
    // dedicated effect below.
  }, [inspectedAgent]);

  // When a persisted child appears for the currently inspected inline card,
  // adopt it so the user sees its real transcript and follow-up composer.
  useEffect(() => {
    if (!inspectedAgent || inspectedAgent.runId || !matchedSubagent) return;
    setSelectedId((prev) => (prev === null ? matchedSubagent.run_id : prev));
  }, [inspectedAgent, matchedSubagent]);

  // Build the row list: persisted subagents plus any inline-only inspection
  // that has no run id yet and no matching persisted child.
  const rows = useMemo<AgentRow[]>(() => {
    const fromServer: AgentRow[] = subagents.map((s) => ({
      key: s.run_id,
      runId: s.run_id,
      role: s.role,
      kind: s.kind,
      title: s.title,
      status: s.status,
      turnCount: s.turn_count,
    }));
    if (inspectedAgent && !inspectedAgent.runId && !matchedSubagent) {
      fromServer.unshift({
        key: 'inline',
        role: inspectedAgent.role,
        title: inspectedAgent.title,
        inlinePrompt: inspectedAgent.prompt,
        inlineOutput: inspectedAgent.output,
      });
    }
    return fromServer;
  }, [subagents, inspectedAgent, matchedSubagent]);

  const selected = useMemo(() => {
    if (selectedId) {
      const found = rows.find((r) => r.runId === selectedId);
      if (found) return found;
      // An inspected run id that the server has not listed yet is waited for
      // (and polled) instead of falling through to an unrelated row.
      if (inspectedAgent?.runId === selectedId) return null;
    }
    if (inspectedAgent && !inspectedAgent.runId) {
      const inline = rows.find((r) => r.key === 'inline');
      if (inline) return inline;
      if (matchedSubagent) {
        return rows.find((r) => r.runId === matchedSubagent.run_id) ?? null;
      }
    }
    return rows[0] ?? null;
  }, [rows, selectedId, inspectedAgent, matchedSubagent]);

  const selectedRunId = selected?.runId;

  const loadTranscript = useCallback(async (runId: string) => {
    setTranscriptLoading(true);
    setTranscriptError(null);
    try {
      const history = await api.runHistory(runId);
      setTranscript(history);
    } catch (err) {
      setTranscript(null);
      setTranscriptError(err instanceof Error ? err.message : String(err));
    } finally {
      setTranscriptLoading(false);
    }
  }, []);

  const inlinePreview = selected && !selected.runId ? selected : null;
  const inlineActive = Boolean(inlinePreview);
  const inlinePrompt = inlinePreview?.inlinePrompt;
  const inlineOutput = inlinePreview?.inlineOutput;
  const inlineTitle = inlinePreview?.title;
  const inlineRole = inlinePreview?.role;
  const inlineStatus = inlinePreview?.status;

  useEffect(() => {
    setTranscript(null);
    setSendError(null);
    if (selectedRunId) void loadTranscript(selectedRunId);
    else if (inlineActive) {
      // Inline-only preview: synthesize a one-turn transcript from the card.
      setTranscript({
        seq: 0,
        title: inlineTitle ?? inlineRole,
        status: inlineStatus ?? 'done',
        turns: [
          {
            user: inlinePrompt ?? '',
            steps: [],
            answer: inlineOutput ?? '',
          },
        ],
      });
    }
  }, [
    selectedRunId,
    inlineActive,
    inlinePrompt,
    inlineOutput,
    inlineTitle,
    inlineRole,
    inlineStatus,
    loadTranscript,
  ]);

  // Keep the panel live while a child subagent is running or an inspected
  // card is still waiting for its persisted row to show up.
  const hasRunningSubagent = useMemo(
    () => subagents.some((s) => (s.status ?? '').toLowerCase() === 'running'),
    [subagents],
  );
  const selectedIsRunning = (selected?.status ?? '').toLowerCase() === 'running';
  const inspectedRunId = inspectedAgent?.runId ?? matchedSubagent?.run_id ?? null;
  const inspectedListed = inspectedRunId
    ? subagents.some((s) => s.run_id === inspectedRunId)
    : false;
  const waitingForMatch = Boolean(inspectedAgent) && !inspectedListed;
  const shouldPoll = Boolean(activeRunId) && (hasRunningSubagent || waitingForMatch);

  useEffect(() => {
    if (!shouldPoll) return;
    const timer = window.setInterval(() => {
      void loadSubagents();
      if (selectedRunId && selectedIsRunning) void loadTranscript(selectedRunId);
    }, SUBAGENT_POLL_MS);
    return () => window.clearInterval(timer);
  }, [shouldPoll, selectedRunId, selectedIsRunning, loadSubagents, loadTranscript]);

  useEffect(() => {
    const el = scrollRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [transcript, selectedRunId]);

  const sendFollowUp = async () => {
    const text = followUp.trim();
    if (!text || !selectedRunId || sending) return;
    setSending(true);
    setSendError(null);
    try {
      await api.continueRun(selectedRunId, text);
      setFollowUp('');
      // Give the run a moment to record its first checkpoint, then refresh.
      await new Promise((resolve) => setTimeout(resolve, 400));
      await loadTranscript(selectedRunId);
      setRefreshKey((k) => k + 1);
    } catch (err) {
      setSendError(err instanceof Error ? err.message : String(err));
    } finally {
      setSending(false);
    }
  };

  return (
    <>
      <div style={{ display: 'flex', alignItems: 'center', gap: 8, padding: '4px 4px 0' }}>
        <span style={{ fontSize: 11, fontWeight: 600, color: 'var(--text-muted)', textTransform: 'uppercase', letterSpacing: '0.06em' }}>
          Subagents
        </span>
        <div style={{ flex: 1 }} />
        <button
          type="button"
          className="zf-icon-btn"
          onClick={() => {
            setRefreshKey((k) => k + 1);
            if (selectedRunId) void loadTranscript(selectedRunId);
          }}
          title="Refresh subagents"
          aria-label="Refresh subagents"
        >
          <RefreshCw size={14} style={listLoading || transcriptLoading ? spinStyle : undefined} />
        </button>
      </div>

      {!activeRunId && (
        <div style={{ fontSize: 12.5, color: 'var(--text-muted)', padding: '8px 4px' }}>
          Select a conversation to see its subagents.
        </div>
      )}
      {listError && <div style={{ fontSize: 12, color: 'var(--diff-del-text)', padding: '0 4px' }}>{listError}</div>}

      {rows.length > 0 && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
          {rows.map((row) => {
            const active = selected?.key === row.key;
            return (
              <button
                key={row.key}
                type="button"
                onClick={() => {
                  setSelectedId(row.runId ?? null);
                }}
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: 8,
                  textAlign: 'left',
                  padding: '7px 9px',
                  borderRadius: 8,
                  background: active ? 'var(--surface-active)' : undefined,
                  border: '1px solid var(--border-color)',
                  color: 'var(--text-primary)',
                  fontSize: 12.5,
                }}
              >
                <Sparkles size={13} color="#6366f1" />
                <span style={{ display: 'flex', flexDirection: 'column', minWidth: 0, flex: 1 }}>
                  <span style={{ fontWeight: 600, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                    {row.role || 'agent'}
                    {row.kind ? <span style={{ fontWeight: 500, color: 'var(--text-muted)' }}> · {row.kind}</span> : null}
                  </span>
                  <span style={{ fontSize: 11, color: 'var(--text-muted)', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                    {row.title || row.runId || 'inline'}
                  </span>
                </span>
                {row.status && (
                  <span style={{ fontSize: 10.5, fontWeight: 600, color: statusColor(row.status) }}>
                    {row.status}
                  </span>
                )}
              </button>
            );
          })}
        </div>
      )}

      {!listLoading && rows.length === 0 && activeRunId && !inspectedAgent && (
        <div style={{ fontSize: 12.5, color: 'var(--text-muted)', padding: '8px 4px' }}>
          No subagents yet. When the assistant delegates with the `task` tool, they appear here.
        </div>
      )}

      {selected && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 8, marginTop: 4 }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 6, padding: '0 2px' }}>
            <Bot size={14} color="var(--text-muted)" />
            <span style={{ fontSize: 12.5, fontWeight: 600, color: 'var(--text-primary)', minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
              {selected.role || 'agent'}
            </span>
            {selected.runId && (
              <span style={{ fontSize: 10.5, color: 'var(--text-muted)', fontFamily: '"SF Mono", ui-monospace, monospace', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={selected.runId}>
                {selected.runId}
              </span>
            )}
          </div>

          <div
            ref={scrollRef}
            style={{
              border: '1px solid var(--border-color)',
              borderRadius: 10,
              background: 'var(--surface-bg)',
              padding: 10,
              maxHeight: 340,
              overflowY: 'auto',
            }}
          >
            {transcriptLoading && !transcript && (
              <div style={{ fontSize: 12.5, color: 'var(--text-muted)' }}>Loading transcript…</div>
            )}
            {transcriptError && (
              <div style={{ fontSize: 12, color: 'var(--diff-del-text)' }}>{transcriptError}</div>
            )}
            {transcript && <AgentTranscript history={transcript} />}
          </div>

          {selected.runId ? (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
              <div style={{ display: 'flex', gap: 6 }}>
                <textarea
                  value={followUp}
                  onChange={(e) => setFollowUp(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' && !e.shiftKey) {
                      e.preventDefault();
                      void sendFollowUp();
                    }
                  }}
                  rows={2}
                  placeholder={`Continue this ${selected.role || 'subagent'}…`}
                  disabled={sending}
                  style={{
                    flex: 1,
                    minWidth: 0,
                    resize: 'vertical',
                    padding: '7px 9px',
                    borderRadius: 8,
                    border: '1px solid var(--border-color)',
                    background: 'var(--canvas-bg)',
                    color: 'var(--text-primary)',
                    fontSize: 12.5,
                    fontFamily: 'inherit',
                  }}
                />
                <button
                  type="button"
                  className="zf-btn primary"
                  disabled={sending || !followUp.trim()}
                  onClick={() => void sendFollowUp()}
                  style={{ alignSelf: 'flex-end', padding: '7px 10px' }}
                  title="Send follow-up to this subagent"
                  aria-label="Send follow-up to this subagent"
                >
                  <Send size={14} />
                </button>
              </div>
              {sendError && <div style={{ fontSize: 12, color: 'var(--diff-del-text)' }}>{sendError}</div>}
            </div>
          ) : (
            <div style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
              This preview is from a task card; follow-up requires a persisted subagent.
            </div>
          )}
        </div>
      )}
    </>
  );
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function shortPath(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  if (parts.length <= 2) return path;
  return `…/${parts.slice(-2).join('/')}`;
}

function DiffViewer({ diff }: { diff: string }) {
  const lines = diff.replace(/\r\n?/g, '\n').split('\n');
  return (
    <div
      className="zf-diff"
      style={{
        border: '1px solid var(--border-color)',
        borderRadius: 10,
        background: 'var(--surface-bg)',
        overflow: 'auto',
        maxHeight: 420,
        padding: '6px 0',
      }}
    >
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

function ChangesTab() {
  const [summary, setSummary] = useState<WorkspaceDiff | null>(null);
  const [files, setFiles] = useState<WorkspaceDiff[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [fileDiff, setFileDiff] = useState<WorkspaceDiff | null>(null);
  const [fileLoading, setFileLoading] = useState(false);

  const loadSummary = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const data = await api.workspaceDiff();
      setSummary(data);
      const listed = (data as WorkspaceDiff & { files?: WorkspaceDiff[] }).files;
      setFiles(Array.isArray(listed) ? listed : []);
      if (selected && listed && !listed.some((f) => f.path === selected)) {
        setSelected(null);
        setFileDiff(null);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
      setSummary(null);
      setFiles([]);
    } finally {
      setLoading(false);
    }
  }, [selected]);

  useEffect(() => {
    void loadSummary();
  }, [loadSummary]);

  const selectFile = async (path: string) => {
    setSelected(path);
    setFileLoading(true);
    setError(null);
    try {
      setFileDiff(await api.workspaceDiff(path));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
      setFileDiff(null);
    } finally {
      setFileLoading(false);
    }
  };

  const branch = (summary as (WorkspaceDiff & { branch?: string; git_branch?: string }) | null)?.branch ??
    (summary as (WorkspaceDiff & { git_branch?: string }) | null)?.git_branch ??
    null;

  return (
    <>
      <div style={{ display: 'flex', alignItems: 'center', gap: 8, padding: '4px 4px 0' }}>
        <span style={{ fontSize: 11, fontWeight: 600, color: 'var(--text-muted)', textTransform: 'uppercase', letterSpacing: '0.06em' }}>
          Changes
        </span>
        <div style={{ flex: 1 }} />
        <button type="button" className="zf-icon-btn" onClick={() => void loadSummary()} title="Refresh diff" aria-label="Refresh diff">
          <RefreshCw size={14} style={loading ? spinStyle : undefined} />
        </button>
      </div>

      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: 8,
          padding: '8px 10px',
          borderRadius: 10,
          border: '1px solid var(--border-color)',
          background: 'var(--surface-bg)',
          fontSize: 12.5,
        }}
      >
        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6, minWidth: 0, color: 'var(--text-secondary)' }}>
          <GitBranch size={13} />
          <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
            {branch || 'workspace'}
          </span>
        </span>
        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8, flexShrink: 0, fontSize: 12, fontWeight: 600 }}>
          <span style={{ color: 'var(--diff-add-text)' }}>+{summary?.additions ?? 0}</span>
          <span style={{ color: 'var(--diff-del-text)' }}>−{summary?.deletions ?? 0}</span>
        </span>
      </div>

      {error && <div style={{ fontSize: 12, color: 'var(--diff-del-text)', padding: '0 4px' }}>{error}</div>}

      {loading && files.length === 0 && (
        <div style={{ fontSize: 12.5, color: 'var(--text-muted)', padding: '8px 4px' }}>Loading changes…</div>
      )}

      {!loading && files.length === 0 && !error && (
        <div style={{ fontSize: 12.5, color: 'var(--text-muted)', padding: '8px 4px' }}>
          {summary?.diff ? 'Select a file to inspect its diff.' : 'No modified files in this workspace.'}
        </div>
      )}

      {files.length > 0 && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
          {files.map((file) => {
            const active = file.path === selected;
            return (
              <button
                key={file.path}
                type="button"
                onClick={() => void selectFile(file.path)}
                title={file.path}
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: 8,
                  textAlign: 'left',
                  padding: '7px 9px',
                  borderRadius: 8,
                  background: active ? 'var(--surface-active)' : undefined,
                  color: 'var(--text-primary)',
                  fontSize: 12.5,
                }}
                onMouseEnter={(e) => {
                  if (!active) e.currentTarget.style.background = 'var(--surface-hover)';
                }}
                onMouseLeave={(e) => {
                  if (!active) e.currentTarget.style.background = '';
                }}
              >
                <FileText size={14} color="var(--text-muted)" />
                <span style={{ flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                  {shortPath(file.path)}
                </span>
                <span style={{ display: 'inline-flex', gap: 6, fontSize: 11.5, fontWeight: 600, flexShrink: 0 }}>
                  {file.additions > 0 && <span style={{ color: 'var(--diff-add-text)' }}>+{file.additions}</span>}
                  {file.deletions > 0 && <span style={{ color: 'var(--diff-del-text)' }}>−{file.deletions}</span>}
                </span>
              </button>
            );
          })}
        </div>
      )}

      {(selected || fileDiff) && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 6, marginTop: 4 }}>
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8, padding: '0 4px' }}>
            <span style={{ fontSize: 12, fontWeight: 600, color: 'var(--text-secondary)', minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={selected ?? fileDiff?.path}>
              {selected ?? fileDiff?.path}
            </span>
            <button
              type="button"
              className="zf-icon-btn"
              style={{ width: 22, height: 22 }}
              onClick={() => {
                setSelected(null);
                setFileDiff(null);
              }}
              title="Close diff"
              aria-label="Close diff"
            >
              <X size={13} />
            </button>
          </div>
          {fileLoading ? (
            <div style={{ fontSize: 12.5, color: 'var(--text-muted)', padding: '6px 4px' }}>Loading diff…</div>
          ) : fileDiff ? (
            fileDiff.diff ? (
              <DiffViewer diff={fileDiff.diff} />
            ) : (
              <div style={{ fontSize: 12.5, color: 'var(--text-muted)', padding: '6px 4px' }}>No diff content.</div>
            )
          ) : null}
        </div>
      )}

      {!selected && !fileDiff && summary?.diff && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 6, marginTop: 4 }}>
          <div style={{ fontSize: 12, fontWeight: 600, color: 'var(--text-secondary)', padding: '0 4px' }}>Combined diff</div>
          <DiffViewer diff={summary.diff} />
        </div>
      )}
    </>
  );
}

function ApprovalsTab({
  approvals,
  onResolveApproval,
}: {
  approvals: ApprovalItem[];
  onResolveApproval: (id: string, decision: 'approved' | 'denied') => void | Promise<void>;
}) {
  const [busyId, setBusyId] = useState<string | null>(null);

  const resolve = async (id: string, decision: 'approved' | 'denied') => {
    setBusyId(id);
    try {
      await onResolveApproval(id, decision);
    } finally {
      setBusyId(null);
    }
  };

  const describeKind = (item: ApprovalItem): { label: string; detail: string } => {
    const kind = item.kind;
    if (kind.type === 'shell_command') return { label: 'Shell command', detail: kind.command };
    if (kind.type === 'tool_call') {
      let args = '';
      try {
        args = JSON.stringify(kind.args);
      } catch {
        args = String(kind.args);
      }
      return { label: `Tool · ${kind.name}`, detail: args };
    }
    return { label: 'Sandbox escalation', detail: `${kind.command} (${kind.backend}: ${kind.denial})` };
  };

  if (approvals.length === 0) {
    return (
      <div style={{ display: 'flex', flexDirection: 'column', alignItems: 'center', gap: 8, padding: '28px 10px', color: 'var(--text-muted)', fontSize: 12.5, textAlign: 'center' }}>
        <ShieldCheck size={22} />
        No pending approvals
      </div>
    );
  }

  return (
    <>
      {approvals.map((item) => {
        const { label, detail } = describeKind(item);
        const busy = busyId === item.id;
        return (
          <div key={item.id} className="zf-card" style={{ padding: 10, display: 'flex', flexDirection: 'column', gap: 7 }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 7 }}>
              <ShieldAlert size={14} color="var(--text-muted)" />
              <span style={{ fontWeight: 600, fontSize: 12.5, color: 'var(--text-primary)' }}>{label}</span>
            </div>
            {detail && (
              <pre
                style={{
                  margin: 0,
                  padding: '6px 8px',
                  borderRadius: 8,
                  background: 'var(--code-bg)',
                  border: '1px solid var(--code-border)',
                  fontSize: 11.5,
                  whiteSpace: 'pre-wrap',
                  overflowWrap: 'anywhere',
                  maxHeight: 110,
                  overflowY: 'auto',
                  fontFamily: '"SF Mono", ui-monospace, Menlo, Consolas, monospace',
                }}
              >
                {detail}
              </pre>
            )}
            {item.reason && <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>{item.reason}</div>}
            <div style={{ display: 'flex', gap: 8, marginTop: 2 }}>
              <button
                type="button"
                className="zf-btn primary"
                disabled={busy}
                style={{ flex: 1, justifyContent: 'center', padding: '5px 10px' }}
                onClick={() => void resolve(item.id, 'approved')}
              >
                Approve
              </button>
              <button
                type="button"
                className="zf-btn"
                disabled={busy}
                style={{ flex: 1, justifyContent: 'center', padding: '5px 10px' }}
                onClick={() => void resolve(item.id, 'denied')}
              >
                Deny
              </button>
            </div>
          </div>
        );
      })}
    </>
  );
}

function ArtifactsTab({
  activeRunId,
  onUnreadArtifacts,
}: {
  activeRunId?: string | null;
  onUnreadArtifacts?: () => void;
}) {
  const [artifacts, setArtifacts] = useState<ArtifactInfo[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [lightbox, setLightbox] = useState<ArtifactInfo | null>(null);
  const [refreshKey, setRefreshKey] = useState(0);
  const [scope, setScope] = useState<'session' | 'all'>('session');

  useEffect(() => {
    let cancelled = false;
    const load = async () => {
      if (scope === 'session' && !activeRunId) {
        setArtifacts([]);
        setError(null);
        setLoading(false);
        return;
      }
      setLoading(true);
      setError(null);
      try {
        const { artifacts: list } = await api.artifacts(scope === 'session' ? (activeRunId ?? undefined) : undefined);
        if (!cancelled) setArtifacts(list);
      } catch (err) {
        if (!cancelled) setError(err instanceof Error ? err.message : String(err));
      } finally {
        if (!cancelled) setLoading(false);
      }
    };
    void load();
    return () => {
      cancelled = true;
    };
  }, [refreshKey, activeRunId, scope]);

  useEffect(() => {
    const handler = () => setRefreshKey((k) => k + 1);
    window.addEventListener('zf:artifacts-refresh', handler);
    return () => window.removeEventListener('zf:artifacts-refresh', handler);
  }, []);

  const isImage = (a: ArtifactInfo) => a.mime_type.startsWith('image/') || /\.(png|jpe?g|webp|gif)$/i.test(a.filename);
  const images = useMemo(() => artifacts.filter(isImage), [artifacts]);
  const others = useMemo(() => artifacts.filter((a) => !isImage(a)), [artifacts]);

  return (
    <>
      <div style={{ display: 'flex', alignItems: 'center', gap: 8, padding: '4px 4px 0' }}>
        <span style={{ fontSize: 11, fontWeight: 600, color: 'var(--text-muted)', textTransform: 'uppercase', letterSpacing: '0.06em' }}>
          Artifacts
        </span>
        <div style={{ flex: 1 }} />
        <div
          style={{
            display: 'inline-flex',
            borderRadius: 999,
            border: '1px solid var(--border-color)',
            padding: 2,
            gap: 2,
          }}
        >
          {(['session', 'all'] as const).map((mode) => (
            <button
              key={mode}
              type="button"
              onClick={() => setScope(mode)}
              style={{
                border: 'none',
                borderRadius: 999,
                padding: '2px 8px',
                fontSize: 11,
                fontWeight: 600,
                cursor: 'pointer',
                background: scope === mode ? 'var(--surface-active)' : 'transparent',
                color: scope === mode ? 'var(--text-primary)' : 'var(--text-muted)',
              }}
            >
              {mode === 'session' ? 'This chat' : 'All'}
            </button>
          ))}
        </div>
        <button
          type="button"
          className="zf-icon-btn"
          onClick={() => {
            setRefreshKey((k) => k + 1);
            onUnreadArtifacts?.();
          }}
          title="Refresh artifacts"
          aria-label="Refresh artifacts"
        >
          <RefreshCw size={14} style={loading ? spinStyle : undefined} />
        </button>
      </div>

      {error && <div style={{ fontSize: 12, color: 'var(--diff-del-text)', padding: '0 4px' }}>{error}</div>}

      {loading && artifacts.length === 0 && (
        <div style={{ fontSize: 12.5, color: 'var(--text-muted)', padding: '8px 4px' }}>Loading artifacts…</div>
      )}

      {!loading && artifacts.length === 0 && !error && (
        <div style={{ fontSize: 12.5, color: 'var(--text-muted)', padding: '8px 4px' }}>No artifacts yet.</div>
      )}

      {images.length > 0 && (
        <div style={{ display: 'grid', gridTemplateColumns: 'repeat(2, minmax(0, 1fr))', gap: 8 }}>
          {images.map((artifact) => (
            <button
              key={artifact.id}
              type="button"
              onClick={() => setLightbox(artifact)}
              style={{
                border: '1px solid var(--border-color)',
                borderRadius: 10,
                overflow: 'hidden',
                background: 'var(--surface-bg)',
                display: 'flex',
                flexDirection: 'column',
                textAlign: 'left',
              }}
              title={artifact.filename}
            >
              <img
                src={`/artifacts/${artifact.id}`}
                alt={artifact.filename}
                style={{ width: '100%', height: 84, objectFit: 'cover', display: 'block' }}
              />
              <span style={{ padding: '5px 7px', fontSize: 11, color: 'var(--text-secondary)', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                {artifact.filename}
              </span>
            </button>
          ))}
        </div>
      )}

      {others.length > 0 && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
          {others.map((artifact) => (
            <a
              key={artifact.id}
              href={`/artifacts/${artifact.id}`}
              target="_blank"
              rel="noreferrer noopener"
              style={{
                display: 'flex',
                alignItems: 'center',
                gap: 8,
                padding: '8px 10px',
                borderRadius: 10,
                border: '1px solid var(--border-color)',
                background: 'var(--surface-bg)',
                color: 'var(--text-primary)',
                textDecoration: 'none',
              }}
              title={artifact.filename}
            >
              {artifact.mime_type.startsWith('image/') ? <ImageIcon size={15} color="var(--text-muted)" /> : <FileText size={15} color="var(--text-muted)" />}
              <span style={{ flex: 1, minWidth: 0, display: 'flex', flexDirection: 'column' }}>
                <span style={{ fontSize: 12.5, fontWeight: 500, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                  {artifact.filename}
                </span>
                <span style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                  {artifact.mime_type || 'file'} · {formatBytes(artifact.size_bytes)}
                </span>
              </span>
            </a>
          ))}
        </div>
      )}

      {lightbox && (
        <div
          className="zf-modal-backdrop"
          onClick={() => setLightbox(null)}
          style={{ zIndex: 120 }}
        >
          <div
            onClick={(e) => e.stopPropagation()}
            style={{
              position: 'relative',
              maxWidth: 'calc(100vw - 80px)',
              maxHeight: 'calc(100vh - 80px)',
              display: 'flex',
              flexDirection: 'column',
              alignItems: 'center',
              gap: 10,
              padding: 14,
              borderRadius: 16,
              background: 'var(--canvas-bg)',
              border: '1px solid var(--border-color)',
              boxShadow: 'var(--shadow-pop)',
            }}
          >
            <button
              type="button"
              className="zf-icon-btn"
              onClick={() => setLightbox(null)}
              title="Close"
              aria-label="Close"
              style={{ position: 'absolute', top: 8, right: 8, background: 'var(--surface-bg)' }}
            >
              <X size={16} />
            </button>
            <img
              src={`/artifacts/${lightbox.id}`}
              alt={lightbox.filename}
              style={{ maxWidth: 'calc(100vw - 120px)', maxHeight: 'calc(100vh - 160px)', objectFit: 'contain', borderRadius: 10, display: 'block' }}
            />
            <div style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>
              {lightbox.filename} · {formatBytes(lightbox.size_bytes)}
            </div>
          </div>
        </div>
      )}
    </>
  );
}

const SESSION_POLL_MS = 2000;

function sessionStateBadgeTone(state: ComputerSessionSnapshot['state']): BadgeTone {
  switch (state) {
    case 'running':
      return 'busy';
    case 'completed':
      return 'ok';
    case 'failed':
      return 'warn';
    default:
      return 'idle';
  }
}

function sessionStateLabel(state: ComputerSessionSnapshot['state']): string {
  switch (state) {
    case 'running':
      return 'Running';
    case 'completed':
      return 'Completed';
    case 'stopped':
      return 'Stopped';
    case 'failed':
      return 'Failed';
    default:
      return 'Idle';
  }
}

/** Formats a millisecond average for the compact metrics chips. */
function formatMs(value: number | undefined | null): string {
  if (!Number.isFinite(value ?? 0) || (value ?? 0) <= 0) return '0 ms';
  const n = value as number;
  return n >= 100 ? `${Math.round(n)} ms` : `${n.toFixed(1)} ms`;
}

function MetricChip({ label, value, title }: { label: string; value: string; title?: string }) {
  return (
    <span
      title={title}
      style={{
        display: 'inline-flex',
        alignItems: 'center',
        gap: 4,
        padding: '2px 7px',
        borderRadius: 999,
        border: '1px solid var(--border-color)',
        background: 'var(--canvas-bg)',
        fontSize: 11,
        color: 'var(--text-secondary)',
        whiteSpace: 'nowrap',
      }}
    >
      <span style={{ color: 'var(--text-muted)' }}>{label}</span>
      <span style={{ fontWeight: 600, color: 'var(--text-primary)' }}>{value}</span>
    </span>
  );
}

/** Live view + controls for the independent `ComputerUseSession` runtime:
 * polls `GET /computer/session`, shows state/goal/latency telemetry and lets
 * the operator steer or stop the session directly from the Desktop tab. */
function SessionPanel() {
  const [session, setSession] = useState<ComputerSessionStatus | null>(null);
  const [steerDraft, setSteerDraft] = useState('');
  const [steerBusy, setSteerBusy] = useState(false);
  const [stopBusy, setStopBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      const res = await api.computerSession();
      setSession(res);
      setError(null);
    } catch (err) {
      // Older servers without the session routes answer 404; hide quietly.
      const status = (err as { status?: number } | null)?.status;
      if (status === 404) {
        setSession(null);
        return;
      }
      setError(err instanceof Error ? err.message : String(err));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  // Poll quickly while a session runs so latency/frame telemetry stays live,
  // and slowly otherwise to discover a newly started session.
  const active = Boolean(session?.active);
  useEffect(() => {
    const timer = window.setInterval(() => void load(), active ? SESSION_POLL_MS : 5000);
    return () => window.clearInterval(timer);
  }, [active, load]);

  const steer = async () => {
    const text = steerDraft.trim();
    if (!text || steerBusy) return;
    setSteerBusy(true);
    setNote(null);
    try {
      await api.steerComputerSession(text);
      setSteerDraft('');
      setNote('Steer sent');
      await load();
    } catch (err) {
      setNote(err instanceof Error ? err.message : String(err));
    } finally {
      setSteerBusy(false);
    }
  };

  const stop = async () => {
    if (stopBusy) return;
    setStopBusy(true);
    setNote(null);
    try {
      await api.stopComputerSession();
      setNote('Stop requested');
      await load();
    } catch (err) {
      setNote(err instanceof Error ? err.message : String(err));
    } finally {
      setStopBusy(false);
    }
  };

  const snap = session?.session ?? null;
  // Stay hidden when there is no session or snapshot (and not active).
  if (!active && !snap) {
    if (error) {
      return <div style={{ fontSize: 12, color: 'var(--diff-del-text)', padding: '0 4px' }}>{error}</div>;
    }
    return null;
  }

  const m = snap?.metrics;
  const frames = m ? `${m.frames_changed}/${m.frames_captured}` : '0/0';
  const stale = m?.stale_frames_dropped ?? 0;
  const actions = m?.actions_executed ?? 0;
  const vla = m?.vla_delegations ?? 0;

  return (
    <div
      style={{
        display: 'flex',
        flexDirection: 'column',
        gap: 8,
        padding: '9px 10px',
        borderRadius: 10,
        border: '1px solid var(--border-color)',
        background: 'var(--surface-bg)',
        fontSize: 12.5,
      }}
    >
      <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
        <span style={{ fontSize: 11, fontWeight: 600, color: 'var(--text-muted)', textTransform: 'uppercase', letterSpacing: '0.06em' }}>
          Computer-Use Session
        </span>
        <div style={{ flex: 1 }} />
        {snap && (
          <span className="zf-badge" style={badgeStyle(sessionStateBadgeTone(snap.state))}>
            {active && snap.state !== 'running' ? 'Active' : sessionStateLabel(snap.state)}
          </span>
        )}
      </div>

      {snap ? (
        <>
          <div
            style={{
              fontSize: 12,
              color: snap.state === 'failed' ? 'var(--diff-del-text)' : 'var(--text-primary)',
              overflow: 'hidden',
              textOverflow: 'ellipsis',
              whiteSpace: 'nowrap',
            }}
            title={snap.goal || snap.detail || ''}
          >
            {snap.goal || 'No goal set'}
          </div>
          {snap.detail && snap.detail !== snap.goal && (
            <div
              style={{ fontSize: 11.5, color: 'var(--text-muted)', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}
              title={snap.detail}
            >
              {snap.detail}
            </div>
          )}
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 5 }}>
            <MetricChip label="frames" value={frames} title="Frames changed / frames captured" />
            <MetricChip label="stale" value={String(stale)} title="Stale (unchanged) frames dropped" />
            <MetricChip label="perception" value={formatMs(m?.avg_perception_ms)} title="Mean perception latency" />
            <MetricChip label="policy" value={formatMs(m?.avg_policy_ms)} title="Mean policy latency" />
            <MetricChip label="actions" value={String(actions)} title="Actions executed" />
            <MetricChip label="VLA" value={String(vla)} title="VLA delegations" />
          </div>
        </>
      ) : (
        <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>Starting session…</div>
      )}

      {active && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
          <div style={{ display: 'flex', gap: 6 }}>
            <input
              type="text"
              value={steerDraft}
              placeholder="Steer this session…"
              disabled={steerBusy}
              onChange={(e) => setSteerDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault();
                  void steer();
                }
              }}
              style={{
                flex: 1,
                minWidth: 0,
                padding: '5px 8px',
                borderRadius: 7,
                border: '1px solid var(--border-color)',
                background: 'var(--canvas-bg)',
                color: 'var(--text-primary)',
                fontSize: 12,
              }}
            />
            <button
              type="button"
              className="zf-btn primary"
              disabled={steerBusy || !steerDraft.trim()}
              onClick={() => void steer()}
              title="Send steering message to the active session"
              aria-label="Steer session"
              style={{ padding: '5px 9px', fontSize: 12 }}
            >
              <Send size={13} />
              Steer
            </button>
          </div>
          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <button
              type="button"
              className="zf-btn"
              disabled={stopBusy}
              onClick={() => void stop()}
              title="Stop the active computer-use session"
              aria-label="Stop session"
              style={{
                padding: '5px 9px',
                fontSize: 12,
                color: 'var(--diff-del-text)',
                borderColor: 'var(--diff-del-text)',
              }}
            >
              <Square size={12} />
              Stop Session
            </button>
            {note && <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>{note}</span>}
          </div>
        </div>
      )}
      {!active && note && <div style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>{note}</div>}
      {error && <div style={{ fontSize: 12, color: 'var(--diff-del-text)' }}>{error}</div>}
    </div>
  );
}

function DesktopTab({ onLaunchControlMode }: { onLaunchControlMode?: () => void }) {
  const [status, setStatus] = useState<ComputerStatus | null>(null);
  const [caps, setCaps] = useState<ComputerCapabilities | null>(null);
  const [config, setConfig] = useState<ComputerConfig | null>(null);
  const [endpointDraft, setEndpointDraft] = useState('');
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [preview, setPreview] = useState<string | null>(null);
  const [captureNote, setCaptureNote] = useState<string | null>(null);

  const loadStatus = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const nextStatus = await api.computerStatus();
      setStatus(nextStatus);
      // Capabilities and config live on the Computer Use 2.0 kernel; a server
      // without it answers 404, so failures here are non-fatal.
      const [capsRes, configRes] = await Promise.allSettled([
        api.computerCapabilities(),
        api.computerConfig(),
      ]);
      if (capsRes.status === 'fulfilled') setCaps(capsRes.value);
      else setCaps(null);
      if (configRes.status === 'fulfilled') {
        setConfig(configRes.value);
        setEndpointDraft((draft) => (draft === '' ? configRes.value.vla_endpoint : draft));
      } else {
        setConfig(null);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadStatus();
  }, [loadStatus]);

  const capture = async () => {
    setBusy(true);
    setError(null);
    setCaptureNote(null);
    try {
      const res = await api.computerScreenshot();
      if (res.ok && res.url) {
        setPreview(res.url);
        setCaptureNote('Screenshot captured');
      } else if (res.ok && res.artifact_id) {
        setPreview(`/artifacts/${res.artifact_id}`);
        setCaptureNote('Screenshot captured');
      } else {
        setCaptureNote('Screenshot completed without a preview');
      }
      window.dispatchEvent(new Event('zf:artifacts-refresh'));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const toggleKill = async () => {
    if (!status) return;
    setBusy(true);
    setError(null);
    try {
      if (status.killed) await api.computerResume();
      else await api.computerKill();
      await loadStatus();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const patchConfig = async (patch: Partial<ComputerConfig>) => {
    setBusy(true);
    setError(null);
    try {
      const updated = await api.setComputerConfig(patch);
      setConfig(updated);
      await loadStatus();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const killed = Boolean(status?.killed);
  const enabled = Boolean(status?.enabled);
  const mode: ComputerMode = config?.mode ?? 'auto';
  const dryRun = Boolean(config?.dry_run);
  const permissions = caps?.permissions;
  const allPermsOk = Boolean(permissions?.screen_recording && permissions?.accessibility);
  const leaseHolder = caps?.lease_holder ?? null;
  const killSwitchActive = whichIsMacShell();

  const modeOptions: Array<{ value: ComputerMode; label: string }> = [
    { value: 'auto', label: 'Auto' },
    { value: 'traditional', label: 'Traditional' },
    { value: 'local_vla', label: 'Local VLA' },
    { value: 'remote_vla', label: 'Remote VLA' },
  ];

  return (
    <>
      <div style={{ display: 'flex', alignItems: 'center', gap: 8, padding: '4px 4px 0' }}>
        <span style={{ fontSize: 11, fontWeight: 600, color: 'var(--text-muted)', textTransform: 'uppercase', letterSpacing: '0.06em' }}>
          Desktop
        </span>
        <div style={{ flex: 1 }} />
        <button type="button" className="zf-icon-btn" onClick={() => void loadStatus()} title="Refresh status" aria-label="Refresh status">
          <RefreshCw size={14} style={loading ? spinStyle : undefined} />
        </button>
      </div>

      {onLaunchControlMode && (
        <button
          type="button"
          onClick={onLaunchControlMode}
          style={{
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: 10,
            padding: '10px 12px',
            borderRadius: 12,
            border: '1px solid var(--accent-border, rgba(37, 99, 235, 0.35))',
            background: 'linear-gradient(135deg, rgba(37, 99, 235, 0.12), rgba(16, 185, 129, 0.08))',
            color: 'var(--text-primary)',
            textAlign: 'left',
            cursor: 'pointer',
            width: '100%',
          }}
        >
          <span style={{ display: 'flex', alignItems: 'center', gap: 9, minWidth: 0 }}>
            <Sparkles size={16} color="var(--accent-color, #2563eb)" style={{ flexShrink: 0 }} />
            <span style={{ display: 'flex', flexDirection: 'column', gap: 1, minWidth: 0 }}>
              <span style={{ fontSize: 13, fontWeight: 600 }}>Control Mode</span>
              <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                Switch to floating desktop bar · ⌥Space
              </span>
            </span>
          </span>
          <span
            style={{
              fontSize: 11,
              fontWeight: 600,
              padding: '3px 8px',
              borderRadius: 999,
              background: 'var(--surface-bg)',
              border: '1px solid var(--border-color)',
              color: 'var(--text-secondary)',
              flexShrink: 0,
            }}
          >
            Launch
          </span>
        </button>
      )}

      <div
        style={{
          display: 'flex',
          flexDirection: 'column',
          gap: 6,
          padding: '9px 10px',
          borderRadius: 10,
          border: '1px solid var(--border-color)',
          background: 'var(--surface-bg)',
          fontSize: 12.5,
        }}
      >
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
          <span style={{ color: 'var(--text-secondary)' }}>Computer Use</span>
          <span style={{ fontWeight: 600, color: enabled && !killed ? 'var(--diff-add-text)' : 'var(--text-muted)' }}>
            {status ? (killed ? 'Stopped' : enabled ? 'Ready' : 'Disabled') : '…'}
          </span>
        </div>
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
          <span style={{ color: 'var(--text-secondary)' }}>Kill Switch</span>
          <span style={{ fontWeight: 600, color: killed ? 'var(--diff-del-text)' : 'var(--text-muted)' }}>
            {killed ? 'Engaged' : 'Off'}
          </span>
        </div>
        {status?.platform && (
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
            <span style={{ color: 'var(--text-secondary)' }}>Platform</span>
            <span style={{ color: 'var(--text-primary)' }}>{status.platform}</span>
          </div>
        )}
        {caps && (
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
            <span style={{ color: 'var(--text-secondary)' }}>Effective</span>
            <span style={{ color: 'var(--text-primary)' }}>{caps.effective_mode}</span>
          </div>
        )}
      </div>

      <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
        <span
          className="zf-badge"
          title={permissions ? `Screen: ${permissions.screen_recording ? 'ok' : 'missing'} · Accessibility: ${permissions.accessibility ? 'ok' : 'missing'}` : 'Permissions unavailable'}
          style={badgeStyle(allPermsOk ? 'ok' : 'warn')}
        >
          <ShieldCheck size={12} />
          {permissions ? (allPermsOk ? 'Permissions OK' : 'Permissions Missing') : 'Permissions …'}
        </span>
        <span
          className="zf-badge"
          title={leaseHolder ? `Lease held by ${leaseHolder}` : 'No active desktop lease'}
          style={badgeStyle(leaseHolder ? 'busy' : 'idle')}
        >
          {leaseHolder ? 'Lease Active' : 'Lease Free'}
        </span>
        {killSwitchActive && (
          <span className="zf-badge" title="Press Esc twice within 450ms anywhere to stop desktop control" style={badgeStyle('ok')}>
            Double-Esc Kill Switch Active
          </span>
        )}
      </div>

      <SessionPanel />

      {config && (
        <div
          style={{
            display: 'flex',
            flexDirection: 'column',
            gap: 8,
            padding: '9px 10px',
            borderRadius: 10,
            border: '1px solid var(--border-color)',
            background: 'var(--surface-bg)',
            fontSize: 12.5,
          }}
        >
          <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span style={{ color: 'var(--text-secondary)' }}>Mode</span>
            <div style={{ display: 'flex', flexWrap: 'wrap', gap: 5 }}>
              {modeOptions.map((opt) => {
                const active = mode === opt.value;
                return (
                  <button
                    key={opt.value}
                    type="button"
                    disabled={busy}
                    onClick={() => void patchConfig({ mode: opt.value })}
                    style={{
                      padding: '4px 8px',
                      borderRadius: 7,
                      border: '1px solid var(--border-color)',
                      fontSize: 11.5,
                      fontWeight: active ? 600 : 500,
                      background: active ? 'var(--surface-active)' : undefined,
                      color: active ? 'var(--text-primary)' : 'var(--text-muted)',
                    }}
                  >
                    {opt.label}
                  </button>
                );
              })}
            </div>
          </div>

          <label style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
            <span style={{ color: 'var(--text-secondary)' }}>Dry-Run Mode</span>
            <input
              type="checkbox"
              checked={dryRun}
              disabled={busy}
              onChange={(e) => void patchConfig({ dry_run: e.target.checked })}
            />
          </label>

          <label style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
            <span style={{ color: 'var(--text-secondary)' }}>Remote Consent</span>
            <input
              type="checkbox"
              checked={Boolean(config.remote_screenshot_consent)}
              disabled={busy}
              onChange={(e) => void patchConfig({ remote_screenshot_consent: e.target.checked })}
            />
          </label>

          <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span style={{ color: 'var(--text-secondary)' }}>VLA Endpoint</span>
            <div style={{ display: 'flex', gap: 6 }}>
              <input
                type="text"
                value={endpointDraft}
                placeholder="http://127.0.0.1:8765"
                disabled={busy}
                onChange={(e) => setEndpointDraft(e.target.value)}
                style={{
                  flex: 1,
                  minWidth: 0,
                  padding: '5px 8px',
                  borderRadius: 7,
                  border: '1px solid var(--border-color)',
                  background: 'var(--canvas-bg)',
                  color: 'var(--text-primary)',
                  fontSize: 12,
                }}
              />
              <button
                type="button"
                className="zf-btn"
                disabled={busy || endpointDraft === config.vla_endpoint}
                onClick={() => void patchConfig({ vla_endpoint: endpointDraft })}
                style={{ padding: '5px 9px', fontSize: 12 }}
              >
                Save
              </button>
            </div>
          </div>
        </div>
      )}

      {error && <div style={{ fontSize: 12, color: 'var(--diff-del-text)', padding: '0 4px' }}>{error}</div>}
      {captureNote && !error && <div style={{ fontSize: 12, color: 'var(--text-muted)', padding: '0 4px' }}>{captureNote}</div>}

      <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
        <button
          type="button"
          className="zf-btn primary"
          disabled={busy || !status?.enabled || killed}
          style={{ flex: 1, justifyContent: 'center', padding: '6px 10px' }}
          onClick={() => void capture()}
        >
          <Camera size={14} />
          Capture Screenshot
        </button>
        <button
          type="button"
          className="zf-btn"
          disabled={busy || !status}
          style={{
            flex: 1,
            justifyContent: 'center',
            padding: '6px 10px',
            color: killed ? 'var(--diff-add-text)' : 'var(--diff-del-text)',
            borderColor: killed ? 'var(--diff-add-text)' : 'var(--diff-del-text)',
          }}
          onClick={() => void toggleKill()}
        >
          {killed ? 'Resume' : 'Emergency Kill Switch'}
        </button>
      </div>

      {preview && (
        <button
          type="button"
          onClick={() => window.open(preview, '_blank', 'noopener,noreferrer')}
          style={{
            border: '1px solid var(--border-color)',
            borderRadius: 10,
            overflow: 'hidden',
            background: 'var(--surface-bg)',
            padding: 0,
          }}
          title="Open screenshot"
        >
          <img src={preview} alt="Desktop screenshot" style={{ width: '100%', display: 'block', objectFit: 'contain', maxHeight: 220 }} />
        </button>
      )}

      <InfraPanel compact onWorkerChanged={() => void loadStatus()} />
    </>
  );
}

export function RightPanel({
  activeTab,
  onTabChange,
  approvals,
  onResolveApproval,
  onUnreadArtifacts,
  onClose,
  activeRunId,
  inspectedAgent,
  previewUrl,
  onPreviewUrlChange,
  detectedPreviewUrls,
  onLaunchControlMode,
}: Props) {
  const tabs: Array<{ id: RightTab; label: string; badge?: number }> = [
    { id: 'changes', label: 'Changes' },
    { id: 'preview', label: 'Preview' },
    { id: 'approvals', label: 'Approvals', badge: approvals.length },
    { id: 'artifacts', label: 'Artifacts' },
    { id: 'desktop', label: 'Desktop' },
    { id: 'agents', label: 'Agents' },
  ];

  return (
    <div style={{ display: 'flex', flexDirection: 'column', minWidth: 0, flex: 1, overflow: 'hidden' }}>
      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          gap: 4,
          padding: '10px 10px 8px',
          borderBottom: '1px solid var(--border-color)',
          overflowX: 'auto',
        }}
      >
        {onClose && (
          <button
            type="button"
            className="zf-icon-btn zf-mobile-only"
            onClick={onClose}
            title="Close panel"
            aria-label="Close panel"
            style={{ flexShrink: 0 }}
          >
            <X size={16} />
          </button>
        )}
        {tabs.map((tab) => {
          const active = tab.id === activeTab;
          return (
            <button
              key={tab.id}
              type="button"
              onClick={() => onTabChange(tab.id)}
              style={{
                display: 'inline-flex',
                alignItems: 'center',
                gap: 5,
                padding: '5px 9px',
                borderRadius: 8,
                fontSize: 12,
                fontWeight: active ? 600 : 500,
                background: active ? 'var(--surface-active)' : undefined,
                color: active ? 'var(--text-primary)' : 'var(--text-muted)',
                whiteSpace: 'nowrap',
              }}
              onMouseEnter={(e) => {
                if (!active) e.currentTarget.style.background = 'var(--surface-hover)';
              }}
              onMouseLeave={(e) => {
                if (!active) e.currentTarget.style.background = '';
              }}
            >
              {tab.label}
              {tab.badge ? (
                <span
                  style={{
                    minWidth: 15,
                    height: 15,
                    padding: '0 4px',
                    borderRadius: 999,
                    background: '#ef4444',
                    color: '#fff',
                    fontSize: 9.5,
                    fontWeight: 700,
                    display: 'inline-grid',
                    placeItems: 'center',
                    lineHeight: 1,
                  }}
                >
                  {tab.badge > 9 ? '9+' : tab.badge}
                </span>
              ) : null}
            </button>
          );
        })}
      </div>

      <div className="zf-panel-body" style={{ paddingTop: 10 }}>
        {activeTab === 'changes' && <ChangesTab />}
        {activeTab === 'preview' && (
          <PreviewPane
            url={previewUrl ?? null}
            onUrlChange={(next) => onPreviewUrlChange?.(next)}
            detectedUrls={detectedPreviewUrls ?? []}
          />
        )}
        {activeTab === 'approvals' && <ApprovalsTab approvals={approvals} onResolveApproval={onResolveApproval} />}
        {activeTab === 'artifacts' && (
          <ArtifactsTab activeRunId={activeRunId} onUnreadArtifacts={onUnreadArtifacts} />
        )}
        {activeTab === 'desktop' && <DesktopTab onLaunchControlMode={onLaunchControlMode} />}
        {activeTab === 'agents' && (
          <AgentsTab activeRunId={activeRunId} inspectedAgent={inspectedAgent} />
        )}
      </div>
    </div>
  );
}

export default RightPanel;
