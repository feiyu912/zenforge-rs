import { useCallback, useEffect, useState } from 'react';
import { RefreshCw } from 'lucide-react';
import {
  api,
  type InfraStatus,
  type WorkerSnapshot,
  type WorkerStartOverrides,
} from '../api';
import { HardwareCard } from './infra/HardwareCard';
import { ModelRegistrySection } from './infra/ModelRegistrySection';
import { RouterPreview } from './infra/RouterPreview';
import { WorkerCard, workerDraftDefaults, type WorkerDraft } from './infra/WorkerCard';
import { spinStyle } from './infra/shared';

export interface InfraPanelProps {
  compact?: boolean;
  onWorkerChanged?: () => void;
}

export function InfraPanel({ compact = false, onWorkerChanged }: InfraPanelProps) {
  const [status, setStatus] = useState<InfraStatus | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [drafts, setDrafts] = useState<Record<string, WorkerDraft>>({});

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      setStatus(await api.infraStatus());
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const startWorker = async (w: WorkerSnapshot) => {
    setBusyId(w.id);
    setError(null);
    try {
      const draft = drafts[w.id] ?? workerDraftDefaults(w);
      const overrides: WorkerStartOverrides | undefined =
        w.kind === 'vla-worker'
          ? {
              model_ref: draft.modelRef || null,
              backend: draft.backend === 'auto' ? null : draft.backend,
              vllm_url: draft.backend === 'vllm' && draft.vllmUrl.trim() ? draft.vllmUrl.trim() : null,
            }
          : undefined;
      await api.startInfraWorker(w.id, overrides);
      await load();
      onWorkerChanged?.();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
      await load();
    } finally {
      setBusyId(null);
    }
  };

  const stopWorker = async (w: WorkerSnapshot) => {
    setBusyId(w.id);
    setError(null);
    try {
      await api.stopInfraWorker(w.id);
      await load();
      onWorkerChanged?.();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
      {!compact && (
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <h2 className="zf-modal-title" style={{ margin: 0 }}>
            Infrastructure
          </h2>
          <div style={{ flex: 1 }} />
          <button
            type="button"
            className="zf-btn"
            onClick={() => void load()}
            disabled={loading}
            style={{ padding: '5px 9px', fontSize: 12 }}
          >
            <RefreshCw size={12} style={loading ? spinStyle : undefined} /> Refresh
          </button>
        </div>
      )}

      {error && (
        <div
          style={{
            padding: '7px 10px',
            borderRadius: 8,
            fontSize: 12,
            border: '1px solid var(--diff-del-text)',
            background: 'var(--diff-del-bg)',
            color: 'var(--diff-del-text)',
          }}
        >
          {error}
        </div>
      )}

      <HardwareCard status={status} loading={loading} />

      {status && status.workers.length > 0 && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
          <div
            style={{
              fontSize: 11,
              fontWeight: 600,
              color: 'var(--text-muted)',
              textTransform: 'uppercase',
              letterSpacing: '0.06em',
            }}
          >
            Managed Workers
          </div>
          {status.workers.map((w) => (
            <WorkerCard
              key={w.id}
              worker={w}
              busy={busyId === w.id}
              draft={drafts[w.id] ?? workerDraftDefaults(w)}
              onDraftChange={(next) => setDrafts((prev) => ({ ...prev, [w.id]: next }))}
              onStart={() => void startWorker(w)}
              onStop={() => void stopWorker(w)}
            />
          ))}
        </div>
      )}

      {status && compact && status.workers.length === 0 && (
        <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>No managed workers registered.</div>
      )}

      {!compact && status && (
        <>
          <ModelRegistrySection
            models={status.models}
            onChanged={load}
            onError={setError}
          />
          <RouterPreview />
        </>
      )}
    </div>
  );
}

export default InfraPanel;
