import { useEffect, useState } from 'react';
import {
  Brain,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Download,
  Loader2,
  Monitor,
  Play,
  Square,
  Sparkles,
  X,
  Zap,
} from 'lucide-react';
import {
  api,
  type ComputerSessionSnapshot,
  type ComputerSessionStatus,
  type ZenPilotSetupStatus,
} from '../api';
import { DesktopDiagnostics, SessionPanel, spinStyle } from './RightPanel';
import { InfraPanel } from './InfraPanel';

interface Props {
  /** Launches the Skydive-style floating desktop control bar. */
  onLaunchControlMode?: () => void;
}

const HERO_GOAL_EXAMPLES = [
  'Open Finder and show the Downloads folder',
  'Open Safari and search for the weather in Tokyo',
  'Open Notes and create a note called Meeting Ideas',
];

const REASONING_MODES = [
  {
    value: false,
    label: 'Fast (No-Think)',
    hint: '~1s · best for quick clicks & rapid actions',
    icon: Zap,
  },
  {
    value: true,
    label: 'Smart (Thinking)',
    hint: 'Deeper reasoning for strategy games & complex UI',
    icon: Brain,
  },
] as const;

function sessionStateText(snap: ComputerSessionSnapshot | null): string {
  if (!snap) return 'Idle';
  switch (snap.state) {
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

export function ComputerControlView({ onLaunchControlMode }: Props) {
  const [goal, setGoal] = useState('');
  const [launching, setLaunching] = useState(false);
  const [launchError, setLaunchError] = useState<string | null>(null);
  const [launchNote, setLaunchNote] = useState<string | null>(null);
  const [session, setSession] = useState<ComputerSessionStatus | null>(null);
  const [stopBusy, setStopBusy] = useState(false);
  const [diagnosticsOpen, setDiagnosticsOpen] = useState(false);
  const [vlmThinking, setVlmThinking] = useState(false);
  const [thinkingBusy, setThinkingBusy] = useState(false);
  const [setupStatus, setSetupStatus] = useState<ZenPilotSetupStatus | null>(null);
  const [installBusy, setInstallBusy] = useState(false);
  const [setupError, setSetupError] = useState<string | null>(null);

  const loadSetup = async () => {
    try {
      const res = await api.zenpilotSetup();
      setSetupStatus(res);
    } catch {
      /* best-effort setup probe */
    }
  };

  useEffect(() => {
    void loadSetup();
  }, []);

  useEffect(() => {
    if (setupStatus?.job.state !== 'running') return;
    const timer = window.setInterval(() => void loadSetup(), 1500);
    return () => window.clearInterval(timer);
  }, [setupStatus?.job.state]);

  const startModelInstall = async (target: 'all' | 'vla' | 'asr') => {
    if (installBusy) return;
    setInstallBusy(true);
    setSetupError(null);
    try {
      await api.installZenpilotModels(target);
      await loadSetup();
    } catch (err) {
      setSetupError(err instanceof Error ? err.message : String(err));
    } finally {
      setInstallBusy(false);
    }
  };

  const dismissSetup = async () => {
    try {
      await api.dismissZenpilotSetup();
      await loadSetup();
    } catch (err) {
      setSetupError(err instanceof Error ? err.message : String(err));
    }
  };

  const loadSession = async () => {
    try {
      const res = await api.computerSession();
      setSession(res);
    } catch {
      /* status polling is best-effort */
    }
  };

  // Keep the hero's live status pill fresh while the view is mounted.
  useEffect(() => {
    void loadSession();
    const timer = window.setInterval(() => void loadSession(), 2000);
    return () => window.clearInterval(timer);
  }, []);

  // Load the persisted VLM thinking mode once on mount.
  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        const cfg = await api.computerConfig();
        if (!cancelled) setVlmThinking(Boolean(cfg.vlm_thinking));
      } catch {
        /* config is best-effort; default to Fast */
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  const selectThinking = async (next: boolean) => {
    if (thinkingBusy || next === vlmThinking) return;
    setThinkingBusy(true);
    setLaunchError(null);
    try {
      await api.updateComputerConfig({ vlm_thinking: next });
      setVlmThinking(next);
    } catch (err) {
      setLaunchError(err instanceof Error ? err.message : String(err));
    } finally {
      setThinkingBusy(false);
    }
  };

  const snap = session?.session ?? null;
  const active = Boolean(session?.active);

  const launchGoal = async () => {
    const trimmed = goal.trim();
    if (!trimmed || launching) return;
    setLaunching(true);
    setLaunchError(null);
    setLaunchNote(null);
    try {
      const res = await api.startComputerSession(trimmed, { thinking: vlmThinking });
      if (!res.ok) throw new Error('Could not start computer session');
      setLaunchNote(`Session ${res.session_id} started`);
      setGoal('');
      await loadSession();
    } catch (err) {
      setLaunchError(err instanceof Error ? err.message : String(err));
    } finally {
      setLaunching(false);
    }
  };

  const stopSession = async () => {
    if (stopBusy) return;
    setStopBusy(true);
    setLaunchError(null);
    try {
      await api.stopComputerSession();
      setLaunchNote('Stop requested');
      await loadSession();
    } catch (err) {
      setLaunchError(err instanceof Error ? err.message : String(err));
    } finally {
      setStopBusy(false);
    }
  };

  const showOneTimeSetup =
    setupStatus !== null &&
    (setupStatus.should_show_banner || setupStatus.job.state === 'running');

  return (
    <div className="zf-page">
      <div className="zf-page-inner" style={{ maxWidth: 1040, display: 'flex', flexDirection: 'column', gap: 16 }}>
        {/* ---------- One-Time Local Model Setup (disappears permanently once installed) ---------- */}
        {showOneTimeSetup && setupStatus && (
          <section
            style={{
              borderRadius: 14,
              border: '1px solid var(--border-color)',
              background: 'var(--surface-bg)',
              padding: '16px 18px',
              display: 'flex',
              flexDirection: 'column',
              gap: 10,
            }}
          >
            <div style={{ display: 'flex', alignItems: 'flex-start', justifyContent: 'space-between', gap: 12 }}>
              <div style={{ display: 'flex', alignItems: 'flex-start', gap: 10 }}>
                <div
                  style={{
                    width: 34,
                    height: 34,
                    borderRadius: 10,
                    background: 'rgba(37, 99, 235, 0.12)',
                    color: 'var(--accent)',
                    display: 'grid',
                    placeItems: 'center',
                    flexShrink: 0,
                  }}
                >
                  {setupStatus.job.state === 'running' ? (
                    <Loader2 size={18} style={spinStyle} />
                  ) : setupStatus.job.state === 'completed' ? (
                    <CheckCircle2 size={18} />
                  ) : (
                    <Download size={18} />
                  )}
                </div>
                <div>
                  <div style={{ fontWeight: 600, fontSize: 14 }}>
                    One-Time Local Model Setup ({setupStatus.backend.toUpperCase()})
                  </div>
                  <div style={{ fontSize: 12.5, color: 'var(--text-muted)', marginTop: 2 }}>
                    {setupStatus.recommendation_reason}
                  </div>
                  <div style={{ fontSize: 11.5, color: 'var(--text-muted)', marginTop: 4 }}>
                    Models are stored in <code>{setupStatus.install_dir}</code> and never need to be downloaded again after app updates.
                  </div>
                </div>
              </div>
              {setupStatus.job.state !== 'running' && (
                <button
                  type="button"
                  onClick={dismissSetup}
                  title="Use Cloud Mode / Hide this banner"
                  style={{
                    background: 'transparent',
                    border: 'none',
                    color: 'var(--text-muted)',
                    cursor: 'pointer',
                    padding: 4,
                  }}
                >
                  <X size={16} />
                </button>
              )}
            </div>

            {setupStatus.job.state === 'running' ? (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 12 }}>
                  <span>{setupStatus.job.stage}</span>
                  <span>{setupStatus.job.progress_pct}%</span>
                </div>
                <div
                  style={{
                    height: 6,
                    borderRadius: 999,
                    background: 'var(--border-color)',
                    overflow: 'hidden',
                  }}
                >
                  <div
                    style={{
                      width: `${setupStatus.job.progress_pct}%`,
                      height: '100%',
                      background: 'var(--accent)',
                      transition: 'width 0.3s ease',
                    }}
                  />
                </div>
                {setupStatus.job.logs.length > 0 && (
                  <pre
                    style={{
                      margin: 0,
                      padding: '8px 10px',
                      borderRadius: 8,
                      background: 'var(--bg-subtle, rgba(0,0,0,0.04))',
                      fontSize: 11,
                      maxHeight: 110,
                      overflowY: 'auto',
                      whiteSpace: 'pre-wrap',
                    }}
                  >
                    {setupStatus.job.logs.slice(-6).join('\n')}
                  </pre>
                )}
              </div>
            ) : (
              <div style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
                {setupStatus.recommended_profile !== 'cloud_recommended' ? (
                  <button
                    type="button"
                    disabled={installBusy}
                    onClick={() => void startModelInstall('all')}
                    className="zf-btn zf-btn-primary"
                    style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontSize: 12.5 }}
                  >
                    <Download size={14} />
                    Download Local Models (~{setupStatus.estimated_download_gb.toFixed(1)} GB · One-Time)
                  </button>
                ) : (
                  <button
                    type="button"
                    disabled={installBusy}
                    onClick={() => void startModelInstall('asr')}
                    className="zf-btn zf-btn-primary"
                    style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontSize: 12.5 }}
                  >
                    <Download size={14} />
                    Download Local Voice Only (~{setupStatus.estimated_download_gb.toFixed(1)} GB)
                  </button>
                )}
                <button
                  type="button"
                  onClick={dismissSetup}
                  className="zf-btn"
                  style={{ fontSize: 12.5 }}
                >
                  Skip (Use Cloud Vision)
                </button>
              </div>
            )}

            {(setupError || setupStatus.job.error) && (
              <div style={{ fontSize: 12, color: 'var(--danger-text, #dc2626)' }}>
                {setupError || setupStatus.job.error}
              </div>
            )}
          </section>
        )}

        {/* ---------- Hero ---------- */}
        <section
          style={{
            borderRadius: 16,
            border: '1px solid var(--border-color)',
            background:
              'linear-gradient(135deg, rgba(37, 99, 235, 0.10), rgba(16, 185, 129, 0.07))',
            padding: '20px 22px',
            display: 'flex',
            flexDirection: 'column',
            gap: 14,
          }}
        >
          <div style={{ display: 'flex', alignItems: 'flex-start', gap: 12, flexWrap: 'wrap' }}>
            <div
              style={{
                width: 42,
                height: 42,
                borderRadius: 12,
                background: 'var(--accent)',
                color: 'var(--accent-contrast)',
                display: 'grid',
                placeItems: 'center',
                flexShrink: 0,
              }}
            >
              <Monitor size={22} />
            </div>
            <div style={{ flex: 1, minWidth: 240 }}>
              <div style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
                <h1 className="zf-page-title" style={{ margin: 0 }}>
                  ZenPilot
                </h1>
                <span
                  className="zf-badge"
                  style={{
                    display: 'inline-flex',
                    alignItems: 'center',
                    gap: 5,
                    padding: '2px 8px',
                    borderRadius: 999,
                    border: '1px solid var(--border-color)',
                    background: 'var(--surface-bg)',
                    fontSize: 11,
                    fontWeight: 600,
                    color: active ? 'var(--diff-add-text)' : 'var(--text-muted)',
                  }}
                >
                  <span
                    style={{
                      width: 6,
                      height: 6,
                      borderRadius: '50%',
                      background: active ? 'var(--diff-add-text)' : 'var(--text-muted)',
                    }}
                  />
                  {sessionStateText(snap)}
                </span>
              </div>
              <p className="zf-page-sub" style={{ margin: '4px 0 0' }}>
                Independent real-time desktop control runtime · ScreenCaptureKit + streaming vision
              </p>
            </div>
            {onLaunchControlMode && (
              <button
                type="button"
                className="zf-btn primary"
                onClick={onLaunchControlMode}
                title="Launch ZenPilot (⌥Space)"
                style={{ padding: '9px 14px', fontSize: 13, fontWeight: 600, flexShrink: 0 }}
              >
                <Sparkles size={15} />
                Launch ZenPilot
              </button>
            )}
          </div>

          {/* Reasoning mode: Fast (No-Think) vs Smart (Thinking) */}
          <div
            style={{
              display: 'flex',
              alignItems: 'center',
              gap: 12,
              flexWrap: 'wrap',
            }}
          >
            <span
              style={{
                fontSize: 11,
                fontWeight: 600,
                color: 'var(--text-muted)',
                textTransform: 'uppercase',
                letterSpacing: '0.06em',
              }}
            >
              Mode
            </span>
            <div
              role="group"
              aria-label="ZenPilot reasoning mode"
              style={{
                display: 'inline-flex',
                alignItems: 'center',
                gap: 4,
                padding: 3,
                borderRadius: 11,
                border: '1px solid var(--border-color)',
                background: 'var(--surface-bg)',
              }}
            >
              {REASONING_MODES.map((opt) => {
                const selected = vlmThinking === opt.value;
                const Icon = opt.icon;
                return (
                  <button
                    key={String(opt.value)}
                    type="button"
                    disabled={thinkingBusy}
                    onClick={() => void selectThinking(opt.value)}
                    aria-pressed={selected}
                    title={opt.hint}
                    style={{
                      display: 'inline-flex',
                      alignItems: 'center',
                      gap: 6,
                      padding: '7px 12px',
                      borderRadius: 8,
                      border: `1px solid ${selected ? 'var(--accent)' : 'transparent'}`,
                      background: selected ? 'var(--accent-soft)' : 'transparent',
                      color: selected ? 'var(--accent)' : 'var(--text-secondary)',
                      fontSize: 12.5,
                      fontWeight: selected ? 600 : 500,
                      cursor: thinkingBusy ? 'default' : 'pointer',
                      transition: 'background 0.15s ease, color 0.15s ease, border-color 0.15s ease',
                    }}
                  >
                    <Icon size={14} />
                    {opt.label}
                  </button>
                );
              })}
            </div>
            <span style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              {vlmThinking
                ? 'Deeper reasoning for strategy games & complex UI'
                : '~1s · best for quick clicks & rapid actions'}
            </span>
          </div>

          {/* Inline quick-start goal input */}
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void launchGoal();
            }}
            style={{ display: 'flex', gap: 8, alignItems: 'center', flexWrap: 'wrap' }}
          >
            <input
              type="text"
              value={goal}
              onChange={(e) => setGoal(e.target.value)}
              placeholder="Describe a goal for the computer agent…"
              disabled={launching}
              aria-label="Computer control goal"
              style={{
                flex: 1,
                minWidth: 240,
                padding: '9px 12px',
                borderRadius: 10,
                border: '1px solid var(--border-color)',
                background: 'var(--surface-bg)',
                color: 'var(--text-primary)',
                fontSize: 13,
              }}
            />
            <button
              type="submit"
              className="zf-btn primary"
              disabled={launching || !goal.trim()}
              style={{ padding: '9px 14px', fontSize: 13, fontWeight: 600 }}
            >
              {launching ? <Loader2 size={14} style={spinStyle} /> : <Play size={14} />}
              {launching ? 'Starting…' : 'Launch'}
            </button>
            {active && (
              <button
                type="button"
                className="zf-btn"
                disabled={stopBusy}
                onClick={() => void stopSession()}
                style={{
                  padding: '9px 14px',
                  fontSize: 13,
                  color: 'var(--diff-del-text)',
                  borderColor: 'var(--diff-del-text)',
                }}
                title="Stop the active computer-use session"
              >
                <Square size={13} />
                Stop
              </button>
            )}
          </form>

          {/* Example goals */}
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
            {HERO_GOAL_EXAMPLES.map((example) => (
              <button
                key={example}
                type="button"
                onClick={() => setGoal(example)}
                style={{
                  padding: '4px 10px',
                  borderRadius: 999,
                  border: '1px solid var(--border-color)',
                  background: 'var(--surface-bg)',
                  color: 'var(--text-secondary)',
                  fontSize: 11.5,
                }}
                title={example}
              >
                {example}
              </button>
            ))}
          </div>

          {launchError && (
            <div style={{ fontSize: 12.5, color: 'var(--diff-del-text)' }}>{launchError}</div>
          )}
          {launchNote && !launchError && (
            <div style={{ fontSize: 12.5, color: 'var(--text-muted)' }}>{launchNote}</div>
          )}
        </section>

        {/* ---------- Live Session Panel ---------- */}
        <section style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
          <div
            style={{
              fontSize: 11,
              fontWeight: 600,
              color: 'var(--text-muted)',
              textTransform: 'uppercase',
              letterSpacing: '0.06em',
              padding: '0 2px',
            }}
          >
            Live Session
          </div>
          <SessionPanel />
        </section>

        {/* ---------- Collapsible Diagnostics & Hardware ---------- */}
        <section
          style={{
            borderRadius: 14,
            border: '1px solid var(--border-color)',
            background: 'var(--surface-bg)',
          }}
        >
          <button
            type="button"
            onClick={() => setDiagnosticsOpen((v) => !v)}
            aria-expanded={diagnosticsOpen}
            style={{
              width: '100%',
              display: 'flex',
              alignItems: 'center',
              gap: 8,
              padding: '12px 14px',
              textAlign: 'left',
            }}
          >
            {diagnosticsOpen ? <ChevronDown size={16} /> : <ChevronRight size={16} />}
            <span style={{ fontWeight: 600, fontSize: 13 }}>Diagnostics &amp; Hardware</span>
            <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
              Computer Use status, VLA endpoint, kill switch, workers &amp; models
            </span>
          </button>
          {diagnosticsOpen && (
            <div
              style={{
                display: 'flex',
                flexDirection: 'column',
                gap: 12,
                padding: '0 14px 14px',
                borderTop: '1px solid var(--border-color)',
                paddingTop: 12,
              }}
            >
              <DesktopDiagnostics />
              <InfraPanel compact />
            </div>
          )}
        </section>
      </div>
    </div>
  );
}

export default ComputerControlView;
