import { Cpu, HardDrive } from 'lucide-react';
import type { InfraStatus } from '../../api';
import { Pill, cardStyle, fmtGb } from './shared';

function fmtRam(mb: number): string {
  return mb >= 1024 * 1024 ? fmtGb(mb) : `${Math.round(mb / 1024)} GB`;
}

export function HardwareCard({
  status,
  loading,
}: {
  status: InfraStatus | null;
  loading: boolean;
}) {
  const hardware = status?.hardware;
  const primary = hardware
    ? (hardware.accelerators.find((a) => a.backend === hardware.primary_local_backend) ??
      hardware.accelerators[0])
    : null;
  const allocated = status?.allocated_memory_mb ?? 0;
  const budget = status?.vram_budget_mb ?? 0;
  const usedPct = budget > 0 ? Math.min(100, Math.round((allocated / budget) * 100)) : 0;

  return (
    <div style={cardStyle()}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
        <Cpu size={14} color="var(--accent)" />
        <strong style={{ fontSize: 12.5 }}>Hardware</strong>
        <div style={{ flex: 1 }} />
        {hardware && <Pill label={hardware.primary_local_backend} tone="accent" />}
      </div>
      {hardware ? (
        <>
          <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
            {hardware.cpu_brand} · {hardware.os}/{hardware.arch} · {hardware.cpu_cores} cores ·{' '}
            {fmtRam(hardware.ram_total_mb)} RAM
          </div>
          {primary && (
            <div style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
              Accelerator: {primary.name} · {fmtGb(primary.vram_budget_mb)} budget
              {primary.unified_memory ? ' (unified)' : ''}
            </div>
          )}
          <div>
            <div
              style={{
                display: 'flex',
                justifyContent: 'space-between',
                fontSize: 11,
                color: 'var(--text-muted)',
                marginBottom: 3,
              }}
            >
              <span>VRAM Budget</span>
              <span>
                {fmtGb(allocated)} / {fmtGb(budget)}
              </span>
            </div>
            <div
              style={{
                height: 6,
                borderRadius: 999,
                background: 'var(--surface-active)',
                overflow: 'hidden',
              }}
            >
              <div
                style={{
                  width: `${usedPct}%`,
                  height: '100%',
                  background: 'var(--accent)',
                  transition: 'width 160ms ease',
                }}
              />
            </div>
          </div>
          {status && (
            <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
              <HardDrive size={12} color="var(--text-muted)" />
              <span style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>
                Recommended Swarm Concurrency
              </span>
              <Pill label={`${status.recommended_swarm_concurrency} agents`} tone="ok" />
            </div>
          )}
        </>
      ) : (
        <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
          {loading ? 'Probing hardware…' : 'Hardware status unavailable.'}
        </div>
      )}
    </div>
  );
}
