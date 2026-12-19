import { useState } from 'react';
import { Route } from 'lucide-react';
import { api, type CapabilityRequest, type RoutingDecision } from '../../api';
import { Pill, cardStyle } from './shared';

const ROUTE_PRESETS: Array<{ label: string; req: CapabilityRequest }> = [
  {
    label: 'Computer Use VLA',
    req: { capability: 'gui_vla', priority: 'computer_use_realtime', prefer_local: false, latency_sensitive: true },
  },
  {
    label: 'Interactive Chat',
    req: { capability: 'text', priority: 'interactive', prefer_local: false, latency_sensitive: false },
  },
  {
    label: 'Background Bot',
    req: { capability: 'text', priority: 'background_bot', prefer_local: true, latency_sensitive: false },
  },
  {
    label: 'Subagent',
    req: { capability: 'tool_use', priority: 'subagent', prefer_local: true, latency_sensitive: false },
  },
];

export function RouterPreview() {
  const [decision, setDecision] = useState<{ label: string; result: RoutingDecision } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const run = async (label: string, req: CapabilityRequest) => {
    setBusy(true);
    setError(null);
    try {
      const result = await api.routeInfraCapability(req);
      setDecision({ label, result });
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
        <Route size={13} color="var(--accent)" />
        <span
          style={{
            fontSize: 11,
            fontWeight: 600,
            color: 'var(--text-muted)',
            textTransform: 'uppercase',
            letterSpacing: '0.06em',
          }}
        >
          Live Capability Router Preview
        </span>
      </div>
      <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
        {ROUTE_PRESETS.map((preset) => (
          <button
            key={preset.label}
            type="button"
            className="zf-btn"
            disabled={busy}
            onClick={() => void run(preset.label, preset.req)}
            style={{ padding: '5px 9px', fontSize: 11.5 }}
          >
            {preset.label}
          </button>
        ))}
      </div>
      {error && <div style={{ fontSize: 12, color: 'var(--diff-del-text)' }}>{error}</div>}
      {decision && (
        <div style={{ ...cardStyle(), gap: 4 }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
            <strong style={{ fontSize: 12.5 }}>{decision.label}</strong>
            <Pill label={decision.result.model_name} tone="ok" />
            <Pill label={decision.result.backend} tone="accent" />
            {decision.result.fallback_used && <Pill label="fallback" />}
          </div>
          {decision.result.endpoint && (
            <div
              style={{
                fontSize: 11,
                fontFamily: 'monospace',
                color: 'var(--text-secondary)',
                wordBreak: 'break-all',
              }}
            >
              {decision.result.endpoint}
            </div>
          )}
          <div style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>
            {decision.result.reason}
          </div>
        </div>
      )}
    </div>
  );
}
