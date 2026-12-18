import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  CalendarClock,
  Camera,
  ChevronDown,
  ChevronRight,
  CircleCheck,
  CircleX,
  Loader2,
  Pause,
  Play,
  Send,
  ShieldAlert,
  SlidersHorizontal,
  Terminal,
  Wrench,
  Zap,
} from 'lucide-react';
import {
  api,
  type ApprovalItem,
  type BotInfo,
  type BotThreadResponse,
  type HistoryToolStep,
  type HistoryTurn,
} from '../api';
import Markdown from './Markdown';
import { displayHandle, liveStatusLabel, liveStatusOf, scheduleBadgeLabel } from './botUtils';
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

interface Props {
  bot: BotInfo;
  inspectorOpen: boolean;
  onToggleInspector: () => void;
  onUpdated: (bot: BotInfo) => void;
}

const spinStyle = { animation: 'zf-spin 1s linear infinite' } as const;

const STATUS_COLORS: Record<string, string> = {
  working: 'var(--accent)',
  waiting_approval: '#b45309',
  paused: 'var(--text-muted)',
  idle: 'var(--text-muted)',
};

function approvalKindLabel(kind: ApprovalItem['kind']): string {
  if (kind.type === 'shell_command') return `Shell: ${kind.command}`;
  if (kind.type === 'tool_call') return `Tool: ${kind.name}`;
  return `Escalation: ${kind.command}`;
}

function stepSummary(step: HistoryToolStep): string {
  if (step.name === 'shell_command' || step.name === 'shell') {
    const args = step.args as { command?: string } | null;
    if (args?.command) return args.command;
  }
  const raw = step.args != null ? JSON.stringify(step.args) : '';
  return raw.length > 80 ? `${raw.slice(0, 80)}…` : raw;
}

function ToolStepRow({ step }: { step: HistoryToolStep }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="zf-bot-step">
      <button
        type="button"
        className="zf-bot-step-head"
        onClick={() => setOpen((v) => !v)}
      >
        {open ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
        {step.is_error ? (
          <CircleX size={12} color="var(--diff-del-text)" />
        ) : (
          <Wrench size={12} color="var(--text-muted)" />
        )}
        <span className="zf-bot-step-name">{step.name}</span>
        <span className="zf-bot-step-summary">{stepSummary(step)}</span>
      </button>
      {open && (
        <div className="zf-bot-step-body">
          <pre className="zf-bot-step-pre">
            {JSON.stringify(step.args ?? {}, null, 2)}
          </pre>
          {step.output && <pre className="zf-bot-step-pre">{step.output}</pre>}
        </div>
      )}
    </div>
  );
}

function TurnView({
  turn,
  onOpenImage,
}: {
  turn: HistoryTurn;
  onOpenImage: (src: string, alt?: string) => void;
}) {
  const [thinkingOpen, setThinkingOpen] = useState(false);
  const steps = turn.steps ?? [];
  return (
    <div className="zf-bot-turn">
      {(turn.user || (turn.images && turn.images.length > 0)) && (
        <div className="zf-bot-msg user">
          <div className="zf-bot-bubble user">
            {turn.images && turn.images.length > 0 && (
              <ImageThumbRow
                images={turn.images
                  .filter((img) => Boolean(img.url))
                  .map((img) => ({ src: img.url as string, alt: img.filename }))}
                onOpen={onOpenImage}
              />
            )}
            {turn.user}
          </div>
        </div>
      )}
      {turn.thinking && (
        <div className="zf-bot-thinking">
          <button
            type="button"
            className="zf-bot-step-head"
            onClick={() => setThinkingOpen((v) => !v)}
          >
            {thinkingOpen ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
            Thinking
          </button>
          {thinkingOpen && <div className="zf-bot-thinking-body">{turn.thinking}</div>}
        </div>
      )}
      {steps.length > 0 && (
        <div className="zf-bot-steps">
          {steps.map((step) => (
            <ToolStepRow key={step.id} step={step} />
          ))}
        </div>
      )}
      {turn.answer && (
        <div className="zf-bot-msg bot">
          <div className="zf-bot-bubble bot">
            <Markdown content={turn.answer} />
          </div>
        </div>
      )}
    </div>
  );
}

function ApprovalCard({
  approval,
  busy,
  onResolve,
}: {
  approval: ApprovalItem;
  busy: boolean;
  onResolve: (id: string, decision: 'approved' | 'denied') => void;
}) {
  return (
    <div className="zf-bot-approval">
      <div className="zf-bot-approval-head">
        <ShieldAlert size={14} />
        <span>Approval needed</span>
      </div>
      <div className="zf-bot-approval-kind">
        {approval.kind.type === 'shell_command' ? <Terminal size={12} /> : <Wrench size={12} />}
        <code>{approvalKindLabel(approval.kind)}</code>
      </div>
      <div className="zf-bot-approval-reason">{approval.reason}</div>
      <div className="zf-bot-approval-actions">
        <button
          type="button"
          className="zf-btn primary"
          disabled={busy}
          onClick={() => onResolve(approval.id, 'approved')}
        >
          <CircleCheck size={13} /> Approve
        </button>
        <button
          type="button"
          className="zf-btn"
          disabled={busy}
          onClick={() => onResolve(approval.id, 'denied')}
        >
          <CircleX size={13} /> Deny
        </button>
      </div>
    </div>
  );
}

export function BotThreadPane({ bot, inspectorOpen, onToggleInspector, onUpdated }: Props) {
  const [thread, setThread] = useState<BotThreadResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [sending, setSending] = useState(false);
  const [draft, setDraft] = useState('');
  const [pendingImages, setPendingImages] = useState<PendingImage[]>([]);
  const [dragOver, setDragOver] = useState(false);
  const [lightbox, setLightbox] = useState<{ src: string; alt?: string } | null>(null);
  const [resolvingId, setResolvingId] = useState<string | null>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const fileRef = useRef<HTMLInputElement>(null);
  const taRef = useRef<HTMLTextAreaElement>(null);

  const load = useCallback(async () => {
    try {
      const res = await api.botThread(bot.id);
      setThread(res);
      setError(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, [bot.id]);

  useEffect(() => {
    setLoading(true);
    setThread(null);
    setError(null);
    void load();
  }, [bot.id, load]);

  const liveStatus = thread?.live_status ?? bot.live_status ?? '';
  const liveTone = liveStatusOf({ live_status: liveStatus, enabled: bot.enabled });

  // Poll every 2s while the bot is working so the thread stays live.
  useEffect(() => {
    if (liveStatus !== 'working') return;
    const timer = window.setInterval(() => void load(), 2000);
    return () => window.clearInterval(timer);
  }, [liveStatus, load]);

  const turns = useMemo(() => thread?.history?.turns ?? [], [thread]);

  useEffect(() => {
    const el = scrollRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [turns.length, thread?.pending_approvals?.length]);

  const runNow = async () => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      await api.triggerBot(bot.id);
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const togglePaused = async () => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      onUpdated(await api.toggleBot(bot.id, !bot.enabled));
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const resolveApproval = async (id: string, decision: 'approved' | 'denied') => {
    setResolvingId(id);
    setError(null);
    try {
      await api.resolveApproval(id, decision);
      setThread((prev) =>
        prev ? { ...prev, pending_approvals: prev.pending_approvals.filter((a) => a.id !== id) } : prev,
      );
      void load();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setResolvingId(null);
    }
  };

  const addImageFiles = (files: File[]) => {
    if (files.length === 0) return;
    void Promise.all(files.map((f) => fileToImageAttachment(f).catch(() => null))).then((loaded) => {
      const good = loaded.filter((x): x is PendingImage => Boolean(x));
      if (good.length === 0) return;
      setPendingImages((prev) => [...prev, ...good]);
      window.requestAnimationFrame(() => taRef.current?.focus());
    });
  };

  const send = async () => {
    const text = draft.trim();
    const hasImages = pendingImages.length > 0;
    if ((!text && !hasImages) || sending) return;
    setSending(true);
    setError(null);
    try {
      await api.sendBotMessage(
        bot.id,
        text,
        hasImages ? pendingToInput(pendingImages) : undefined,
      );
      setDraft('');
      setPendingImages([]);
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSending(false);
    }
  };

  const pending = thread?.pending_approvals ?? [];

  return (
    <div className="zf-bot-thread">
      <div className="zf-bot-thread-head">
        <span className="zf-bot-avatar">{bot.avatar || '🤖'}</span>
        <div style={{ minWidth: 0 }}>
          <div className="zf-bot-thread-name">{bot.name}</div>
          <div className="zf-bot-thread-handle">{displayHandle(bot)}</div>
        </div>
        <span
          className="zf-bot-pill"
          style={{ background: 'var(--surface-active)', color: STATUS_COLORS[liveTone] }}
        >
          {liveStatus === 'working' ? (
            <Loader2 size={11} style={spinStyle} />
          ) : (
            <span
              style={{
                width: 6,
                height: 6,
                borderRadius: '50%',
                background: STATUS_COLORS[liveTone],
              }}
            />
          )}
          {liveStatusLabel(liveTone)}
        </span>
        <div style={{ flex: 1 }} />
        <button type="button" className="zf-btn primary" disabled={busy} onClick={() => void runNow()}>
          {busy ? <Loader2 size={13} style={spinStyle} /> : <Zap size={13} />}
          Run Now
        </button>
        <button type="button" className="zf-btn" disabled={busy} onClick={() => void togglePaused()}>
          {bot.enabled ? <Pause size={13} /> : <Play size={13} />}
          {bot.enabled ? 'Pause' : 'Resume'}
        </button>
        <button
          type="button"
          className={`zf-icon-btn${inspectorOpen ? ' active' : ''}`}
          onClick={onToggleInspector}
          title="Toggle inspector"
          aria-label="Toggle inspector"
        >
          <SlidersHorizontal size={16} />
        </button>
      </div>

      {error && <div className="zf-bot-error">{error}</div>}

      <div className="zf-bot-timeline" ref={scrollRef}>
        {loading && !thread ? (
          <div className="zf-bot-empty-note">Loading conversation…</div>
        ) : turns.length === 0 && pending.length === 0 ? (
          <div className="zf-bot-empty">
            <div className="zf-bot-empty-avatar">{bot.avatar || '🤖'}</div>
            <div className="zf-bot-empty-title">Hi, I'm {bot.name}.</div>
            <div className="zf-bot-empty-sub">
              {bot.description || 'I run on a schedule and report back here. Message me or hit Run Now to start.'}
            </div>
            <div className="zf-bot-empty-meta">
              <span className="zf-bot-pill muted">
                <CalendarClock size={11} /> {scheduleBadgeLabel(bot.schedule_spec)}
              </span>
              {bot.instructions && (
                <span className="zf-bot-empty-instructions">{bot.instructions}</span>
              )}
            </div>
            <button type="button" className="zf-btn primary" disabled={busy} onClick={() => void runNow()}>
              <Zap size={13} /> Run Now
            </button>
          </div>
        ) : (
          <>
            {turns.map((turn, i) => (
              <TurnView key={i} turn={turn} onOpenImage={(src, alt) => setLightbox({ src, alt })} />
            ))}
            {pending.map((approval) => (
              <ApprovalCard
                key={approval.id}
                approval={approval}
                busy={resolvingId === approval.id}
                onResolve={(id, decision) => void resolveApproval(id, decision)}
              />
            ))}
            {liveStatus === 'working' && (
              <div className="zf-bot-working-line">
                <Loader2 size={12} style={spinStyle} /> Working…
              </div>
            )}
          </>
        )}
      </div>

      <div
        className="zf-bot-composer"
        style={{
          outline: dragOver ? '2px dashed var(--accent)' : undefined,
          outlineOffset: dragOver ? 2 : undefined,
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
          if (files.length > 0) addImageFiles(files);
        }}
      >
        <div style={{ flex: 1, minWidth: 0, display: 'flex', flexDirection: 'column' }}>
          <ImageAttachmentStrip
            images={pendingImages}
            onRemove={(id) => setPendingImages((prev) => prev.filter((img) => img.id !== id))}
          />
          <textarea
            ref={taRef}
            rows={1}
            value={draft}
            onChange={(e) => setDraft(e.target.value)}
            onPaste={(e) => {
              const files = imageFilesFromClipboard(e.clipboardData);
              if (files.length > 0) {
                e.preventDefault();
                addImageFiles(files);
              }
            }}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
                e.preventDefault();
                void send();
              }
            }}
            placeholder={`Message ${bot.name}… (Enter to send, Shift+Enter for newline)`}
            aria-label="Direct message"
            style={{ width: '100%' }}
          />
        </div>
        <input
          ref={fileRef}
          type="file"
          accept="image/*"
          multiple
          style={{ display: 'none' }}
          onChange={(e) => {
            const files = Array.from(e.target.files ?? []);
            if (files.length > 0) addImageFiles(files);
            e.target.value = '';
          }}
        />
        <button
          type="button"
          className="zf-btn"
          onClick={() => fileRef.current?.click()}
          title="Attach image"
          aria-label="Attach image"
          style={{ alignSelf: 'flex-end', padding: '7px 9px' }}
        >
          <Camera size={13} />
        </button>
        <button
          type="button"
          className="zf-btn primary"
          disabled={(!draft.trim() && pendingImages.length === 0) || sending}
          onClick={() => void send()}
          aria-label="Send message"
        >
          {sending ? <Loader2 size={13} style={spinStyle} /> : <Send size={13} />}
          Send
        </button>
      </div>
      {lightbox && (
        <ImageLightbox src={lightbox.src} alt={lightbox.alt} onClose={() => setLightbox(null)} />
      )}
    </div>
  );
}

export default BotThreadPane;
