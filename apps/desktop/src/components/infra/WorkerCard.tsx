import { useCallback, useEffect, useState } from 'react';
import { RefreshCw, Square, Terminal } from 'lucide-react';
import { api, type WorkerSnapshot } from '../../api';
import {
  Pill,
  VLA_BACKEND_OPTIONS,
  VLA_MODEL_OPTIONS,
  cardStyle,
  inputStyle,
  spinStyle,
  stateTone,
  type WorkerBackendOption,
} from './shared';

export interface WorkerDraft {
  modelRef: string;
  backend: WorkerBackendOption;
  vllmUrl: string;
}

export function workerDraftDefaults(w: WorkerSnapshot): WorkerDraft {
  return { modelRef: w.model_ref || VLA_MODEL_OPTIONS[0].value, backend: 'auto', vllmUrl: '' };
}

export function WorkerCard({
  worker,
  draft,
  onDraftChange,
  onStart,
  onStop,
  busy,
}: {
  worker: WorkerSnapshot;
  draft: WorkerDraft;
  onDraftChange: (next: WorkerDraft) => void;
  onStart: () => void;
  onStop: () => void;
  busy: boolean;
}) {
  const [logsOpen, setLogsOpen] = useState(false);
  const [logs, setLogs] = useState<string[]>(() => worker.recent_logs ?? []);
  const [logsLoading, setLogsLoading] = useState(false);
  const [logsError, setLogsError] = useState<string | null>(null);

  const fetchLogs = useCallback(async () => {
    setLogsLoading(true);
    setLogsError(null);
    try {
      const res = await api.infraWorkerLogs(worker.id);
      setLogs(res.logs);
    } catch (err) {
      setLogsError(err instanceof Error ? err.message : String(err));
    } finally {
      setLogsLoading(false);
    }
  }, [worker.id]);

  useEffect(() => {
    if (logsOpen) void fetchLogs();
  }, [logsOpen, fetchLogs, worker.state]);

  useEffect(() => {
    if (!logsOpen && worker.recent_logs?.length) setLogs(worker.recent_logs);
  }, [worker.recent_logs, logsOpen]);

  const running = worker.state === 'ready' || worker.state === 'starting';
  const isVla = worker.kind === 'vla-worker';

  return (
    <div style={cardStyle()}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
        <strong style={{ fontSize: 12.5 }}>{worker.name}</strong>
        <Pill label={worker.state} tone={worker.state === 'ready' ? 'ok' : undefined} />
        <span style={{ fontSize: 11, color: 'var(--text-muted)', fontFamily: 'monospace' }}>
          {worker.backend}
        </span>
        <div style={{ flex: 1 }} />
        <button
          type="button"
          className="zf-btn"
          disabled={busy || running || worker.state === 'stopping'}
          onClick={onStart}
          style={{ padding: '3px 9px', fontSize: 11.5 }}
        >
          <Square size={11} fill="currentColor" /> Start
        </button>
        <button
          type="button"
          className="zf-btn"
          disabled={busy || worker.state === 'stopped' || worker.state === 'stopping'}
          onClick={onStop}
          style={{ padding: '3px 9px', fontSize: 11.5 }}
        >
          Stop
        </button>
      </div>

      <div style={{ display: 'flex', flexDirection: 'column', gap: 2, fontSize: 11.5, color: 'var(--text-secondary)' }}>
        <span style={{ fontFamily: 'monospace', wordBreak: 'break-all' }}>
          {worker.endpoint || '(no endpoint)'}
        </span>
        <span>
          Model: <span style={{ fontFamily: 'monospace', color: 'var(--text-primary)' }}>{worker.model_ref}</span>
        </span>
        {worker.last_error && (
          <span style={{ color: 'var(--diff-del-text)' }}>Error: {worker.last_error}</span>
        )}
      </div>

      {isVla && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
          <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
            <select
              value={draft.modelRef}
              disabled={busy || running}
              onChange={(e) => onDraftChange({ ...draft, modelRef: e.target.value })}
              style={{ ...inputStyle, flex: 1, minWidth: 140, fontSize: 11.5 }}
            >
              {!VLA_MODEL_OPTIONS.some((o) => o.value === draft.modelRef) && (
                <option value={draft.modelRef}>{draft.modelRef}</option>
              )}
              {VLA_MODEL_OPTIONS.map((o) => (
                <option key={o.value} value={o.value}>
                  {o.label}
                </option>
              ))}
            </select>
            <select
              value={draft.backend}
              disabled={busy || running}
              onChange={(e) => onDraftChange({ ...draft, backend: e.target.value as WorkerBackendOption })}
              style={{ ...inputStyle, fontSize: 11.5 }}
            >
              {!VLA_BACKEND_OPTIONS.some((b) => b.value === draft.backend) && (
                <option value={draft.backend}>{draft.backend}</option>
              )}
              {VLA_BACKEND_OPTIONS.map((b) => (
                <option key={b.value} value={b.value}>
                  {b.label}
                </option>
              ))}
            </select>
          </div>
          {draft.backend === 'vllm' && (
            <input
              type="text"
              value={draft.vllmUrl}
              disabled={busy || running}
              placeholder="vLLM URL (e.g. http://192.168.1.40:8000)"
              onChange={(e) => onDraftChange({ ...draft, vllmUrl: e.target.value })}
              style={{ ...inputStyle, fontSize: 11.5 }}
            />
          )}
        </div>
      )}

      <button
        type="button"
        onClick={() => setLogsOpen((v) => !v)}
        style={{
          alignSelf: 'flex-start',
          display: 'inline-flex',
          alignItems: 'center',
          gap: 5,
          fontSize: 11.5,
          color: 'var(--text-secondary)',
          padding: 0,
        }}
      >
        <Terminal size={12} />
        {logsOpen ? 'Hide logs' : 'Live logs'}
      </button>

      {logsOpen && (
        <div
          style={{
            maxHeight: 160,
            overflowY: 'auto',
            padding: 8,
            borderRadius: 8,
            background: 'var(--code-bg)',
            border: '1px solid var(--code-border)',
            fontFamily: 'monospace',
            fontSize: 11,
            lineHeight: 1.45,
            color: 'var(--text-secondary)',
          }}
        >
          <div style={{ display: 'flex', justifyContent: 'flex-end', marginBottom: 4 }}>
            <button
              type="button"
              className="zf-icon-btn"
              style={{ width: 22, height: 22 }}
              onClick={() => void fetchLogs()}
              title="Refresh logs"
              aria-label="Refresh logs"
            >
              <RefreshCw size={11} style={logsLoading ? spinStyle : undefined} />
            </button>
          </div>
          {logsError && <div style={{ color: 'var(--diff-del-text)' }}>{logsError}</div>}
          {!logsError && logs.length === 0 && <div style={{ color: 'var(--text-muted)' }}>No logs yet.</div>}
          {logs.map((line, i) => (
            <div key={i} style={{ whiteSpace: 'pre-wrap', wordBreak: 'break-all' }}>
              {line}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
