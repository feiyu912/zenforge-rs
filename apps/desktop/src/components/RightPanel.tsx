import { useCallback, useEffect, useMemo, useState, type CSSProperties } from 'react';
import {
  Camera,
  FileText,
  GitBranch,
  Image as ImageIcon,
  RefreshCw,
  ShieldAlert,
  ShieldCheck,
  X,
} from 'lucide-react';
import { api, type ApprovalItem, type ArtifactInfo, type ComputerCapabilities, type ComputerConfig, type ComputerMode, type ComputerStatus, type WorkspaceDiff } from '../api';

export type RightTab = 'changes' | 'approvals' | 'artifacts' | 'desktop';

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

function ArtifactsTab({ onUnreadArtifacts }: { onUnreadArtifacts?: () => void }) {
  const [artifacts, setArtifacts] = useState<ArtifactInfo[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [lightbox, setLightbox] = useState<ArtifactInfo | null>(null);
  const [refreshKey, setRefreshKey] = useState(0);

  useEffect(() => {
    let cancelled = false;
    const load = async () => {
      setLoading(true);
      setError(null);
      try {
        const { artifacts: list } = await api.artifacts();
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
  }, [refreshKey]);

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

function DesktopTab() {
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

      <div style={{ display: 'flex', gap: 8 }}>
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
    </>
  );
}

export function RightPanel({ activeTab, onTabChange, approvals, onResolveApproval, onUnreadArtifacts, onClose }: Props) {
  const tabs: Array<{ id: RightTab; label: string; badge?: number }> = [
    { id: 'changes', label: 'Changes' },
    { id: 'approvals', label: 'Approvals', badge: approvals.length },
    { id: 'artifacts', label: 'Artifacts' },
    { id: 'desktop', label: 'Desktop' },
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
        {activeTab === 'approvals' && <ApprovalsTab approvals={approvals} onResolveApproval={onResolveApproval} />}
        {activeTab === 'artifacts' && <ArtifactsTab onUnreadArtifacts={onUnreadArtifacts} />}
        {activeTab === 'desktop' && <DesktopTab />}
      </div>
    </div>
  );
}

export default RightPanel;
