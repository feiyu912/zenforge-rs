import { useState } from 'react';
import { Plus, Server, Trash2 } from 'lucide-react';
import {
  api,
  type ComputeBackend,
  type ModelCapability,
  type ModelDescriptor,
} from '../../api';
import { CAPABILITY_OPTIONS, Pill, cardStyle, inputStyle } from './shared';

const BACKEND_OPTIONS: ComputeBackend[] = ['metal', 'cuda', 'cpu', 'cloud_api', 'remote_node'];

interface ModelFormState {
  id: string;
  name: string;
  backend: ComputeBackend;
  endpoint: string;
  modelRef: string;
  contextWindow: string;
  capabilities: ModelCapability[];
}

const EMPTY_MODEL_FORM: ModelFormState = {
  id: '',
  name: '',
  backend: 'remote_node',
  endpoint: '',
  modelRef: '',
  contextWindow: '32768',
  capabilities: ['text'],
};

export function ModelRegistrySection({
  models,
  onChanged,
  onError,
}: {
  models: ModelDescriptor[];
  onChanged: () => Promise<void>;
  onError: (message: string | null) => void;
}) {
  const [showAdd, setShowAdd] = useState(false);
  const [form, setForm] = useState<ModelFormState>(EMPTY_MODEL_FORM);
  const [busy, setBusy] = useState(false);

  const toggleCapability = (cap: ModelCapability) => {
    setForm((prev) => ({
      ...prev,
      capabilities: prev.capabilities.includes(cap)
        ? prev.capabilities.filter((c) => c !== cap)
        : [...prev.capabilities, cap],
    }));
  };

  const submit = async () => {
    const id = form.id.trim();
    const name = form.name.trim();
    if (!id || !name) {
      onError('Model id and name are required.');
      return;
    }
    setBusy(true);
    onError(null);
    try {
      const descriptor: ModelDescriptor = {
        id,
        name,
        backend: form.backend,
        capabilities: form.capabilities,
        memory_mb: 0,
        context_window: Math.max(0, Number.parseInt(form.contextWindow || '0', 10) || 0),
        endpoint: form.endpoint.trim() || null,
        model_ref: form.modelRef.trim() || id,
        worker_id: null,
        enabled: true,
        builtin: false,
      };
      await api.upsertInfraModel(descriptor);
      setForm(EMPTY_MODEL_FORM);
      setShowAdd(false);
      await onChanged();
    } catch (err) {
      onError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const remove = async (id: string) => {
    setBusy(true);
    onError(null);
    try {
      await api.deleteInfraModel(id);
      await onChanged();
    } catch (err) {
      onError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
        <span
          style={{
            fontSize: 11,
            fontWeight: 600,
            color: 'var(--text-muted)',
            textTransform: 'uppercase',
            letterSpacing: '0.06em',
          }}
        >
          Model Registry ({models.length})
        </span>
        <div style={{ flex: 1 }} />
        <button
          type="button"
          className="zf-btn"
          onClick={() => setShowAdd((v) => !v)}
          style={{ padding: '4px 9px', fontSize: 11.5 }}
        >
          <Plus size={12} /> Add Remote Node / Model
        </button>
      </div>

      {showAdd && (
        <div style={{ ...cardStyle(), gap: 8 }}>
          <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 8 }}>
            <input
              placeholder="id (e.g. remote-5070ti-vla)"
              value={form.id}
              onChange={(e) => setForm({ ...form, id: e.target.value })}
              style={inputStyle}
            />
            <input
              placeholder="Name (e.g. Remote 5070 Ti VLA)"
              value={form.name}
              onChange={(e) => setForm({ ...form, name: e.target.value })}
              style={inputStyle}
            />
            <select
              value={form.backend}
              onChange={(e) => setForm({ ...form, backend: e.target.value as ComputeBackend })}
              style={inputStyle}
            >
              {BACKEND_OPTIONS.map((b) => (
                <option key={b} value={b}>
                  {b}
                </option>
              ))}
            </select>
            <input
              placeholder="Context window (tokens)"
              value={form.contextWindow}
              onChange={(e) => setForm({ ...form, contextWindow: e.target.value })}
              style={inputStyle}
            />
            <input
              placeholder="Endpoint (http://192.168.x.x:8000)"
              value={form.endpoint}
              onChange={(e) => setForm({ ...form, endpoint: e.target.value })}
              style={{ ...inputStyle, gridColumn: '1 / -1' }}
            />
            <input
              placeholder="Model ref (e.g. Qwen/Qwen2.5-VL-7B-Instruct)"
              value={form.modelRef}
              onChange={(e) => setForm({ ...form, modelRef: e.target.value })}
              style={{ ...inputStyle, gridColumn: '1 / -1' }}
            />
          </div>
          <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
            {CAPABILITY_OPTIONS.map((cap) => {
              const active = form.capabilities.includes(cap);
              return (
                <button
                  key={cap}
                  type="button"
                  onClick={() => toggleCapability(cap)}
                  style={{
                    padding: '3px 8px',
                    borderRadius: 999,
                    fontSize: 11,
                    fontWeight: 600,
                    border: `1px solid ${active ? 'var(--accent)' : 'var(--border-color)'}`,
                    background: active ? 'var(--accent-soft)' : 'transparent',
                    color: active ? 'var(--accent)' : 'var(--text-secondary)',
                  }}
                >
                  {cap}
                </button>
              );
            })}
          </div>
          <div style={{ display: 'flex', gap: 8 }}>
            <button
              type="button"
              className="zf-btn primary"
              disabled={busy}
              onClick={() => void submit()}
              style={{ padding: '5px 10px', fontSize: 12 }}
            >
              Save Model
            </button>
            <button
              type="button"
              className="zf-btn"
              disabled={busy}
              onClick={() => {
                setShowAdd(false);
                setForm(EMPTY_MODEL_FORM);
              }}
              style={{ padding: '5px 10px', fontSize: 12 }}
            >
              Cancel
            </button>
          </div>
        </div>
      )}

      <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
        {models.map((model) => (
          <div
            key={model.id}
            style={{
              display: 'flex',
              alignItems: 'center',
              gap: 8,
              padding: '7px 10px',
              borderRadius: 9,
              border: '1px solid var(--border-color)',
              background: 'var(--surface-bg)',
            }}
          >
            <Server size={14} color="var(--text-muted)" />
            <div style={{ flex: 1, minWidth: 0, display: 'flex', flexDirection: 'column', gap: 3 }}>
              <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                <strong style={{ fontSize: 12.5 }}>{model.name}</strong>
                <Pill label={model.backend} tone="accent" />
                {model.builtin && <Pill label="builtin" />}
                {!model.enabled && <Pill label="disabled" />}
              </div>
              <div style={{ display: 'flex', gap: 4, flexWrap: 'wrap' }}>
                {model.capabilities.map((cap) => (
                  <Pill key={cap} label={cap} />
                ))}
              </div>
              <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                {model.memory_mb > 0 ? `${(model.memory_mb / 1024).toFixed(1)} GB · ` : ''}
                {model.context_window.toLocaleString()} ctx
                {model.endpoint ? ` · ${model.endpoint}` : ''}
              </div>
            </div>
            {!model.builtin && model.id !== 'cloud-primary' && (
              <button
                type="button"
                className="zf-icon-btn"
                disabled={busy}
                onClick={() => void remove(model.id)}
                title="Delete model"
                aria-label="Delete model"
                style={{ color: 'var(--diff-del-text)' }}
              >
                <Trash2 size={14} />
              </button>
            )}
          </div>
        ))}
      </div>
    </div>
  );
}
