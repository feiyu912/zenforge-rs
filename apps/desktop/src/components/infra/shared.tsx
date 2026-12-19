import type { CSSProperties } from 'react';
import type { ModelCapability, WorkerState } from '../../api';

export const spinStyle = { animation: 'zf-spin 1s linear infinite' } as const;

export const VLA_MODEL_OPTIONS = [
  { value: 'mlx-community/Qwen2.5-VL-7B-Instruct-4bit', label: 'Qwen2.5-VL 7B (MLX 4-bit)' },
  { value: 'mlx-community/UI-TARS-1.5-7B-4bit', label: 'UI-TARS 1.5 7B (MLX 4-bit)' },
];

export const WORKER_BACKEND_OPTIONS = ['auto', 'mlx', 'vllm', 'mock'] as const;
export type WorkerBackendOption = (typeof WORKER_BACKEND_OPTIONS)[number];

export const CAPABILITY_OPTIONS: ModelCapability[] = [
  'text',
  'vision',
  'gui_vla',
  'tool_use',
  'reasoning',
];

export function fmtGb(mb: number): string {
  return `${(mb / 1024).toFixed(mb >= 10240 ? 0 : 1)} GB`;
}

export function cardStyle(): CSSProperties {
  return {
    display: 'flex',
    flexDirection: 'column',
    gap: 8,
    padding: '10px 12px',
    borderRadius: 10,
    border: '1px solid var(--border-color)',
    background: 'var(--surface-bg)',
  };
}

export const inputStyle: CSSProperties = {
  padding: '5px 8px',
  borderRadius: 7,
  border: '1px solid var(--border-color)',
  background: 'var(--canvas-bg)',
  fontSize: 12,
  minWidth: 0,
};

export function stateTone(state: WorkerState): { color: string; border: string; bg: string } {
  switch (state) {
    case 'ready':
      return { color: 'var(--diff-add-text)', border: 'var(--diff-add-text)', bg: 'var(--diff-add-bg)' };
    case 'error':
      return { color: 'var(--diff-del-text)', border: 'var(--diff-del-text)', bg: 'var(--diff-del-bg)' };
    case 'starting':
    case 'stopping':
      return { color: 'var(--accent)', border: 'var(--accent)', bg: 'var(--accent-soft)' };
    default:
      return { color: 'var(--text-muted)', border: 'var(--border-color)', bg: 'transparent' };
  }
}

export function Pill({ label, tone }: { label: string; tone?: 'ok' | 'accent' | 'muted' }) {
  return (
    <span
      style={{
        fontSize: 10.5,
        padding: '1px 7px',
        borderRadius: 999,
        border: '1px solid var(--border-color)',
        background:
          tone === 'ok'
            ? 'var(--diff-add-bg)'
            : tone === 'accent'
              ? 'var(--accent-soft)'
              : 'var(--surface-active)',
        color:
          tone === 'ok'
            ? 'var(--diff-add-text)'
            : tone === 'accent'
              ? 'var(--accent)'
              : 'var(--text-secondary)',
        fontWeight: 600,
        whiteSpace: 'nowrap',
      }}
    >
      {label}
    </span>
  );
}
