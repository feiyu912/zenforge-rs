import type { BotInfo } from '../api';

export const AVATAR_PRESETS = [
  '🤖', '🛡️', '📰', '🗒️', '🖥️', '🔬', '🧠', '📊', '🧭', '✉️',
  '🧪', '🧹', '📝', '🔔', '🚀', '🌙', '🦉', '🐝', '🧩', '⚡',
];

export const SCHEDULE_PRESETS: Array<{ label: string; spec: string }> = [
  { label: 'Daily 9:00', spec: '0 9 * * *' },
  { label: 'Every 30m', spec: 'every 30m' },
  { label: 'Every 1h', spec: 'every 1h' },
  { label: 'Every 6h', spec: 'every 6h' },
  { label: '@hourly', spec: '@hourly' },
  { label: '@daily', spec: '@daily' },
  { label: '@weekly', spec: '@weekly' },
];

export const REASONING_EFFORTS = ['auto', 'off', 'low', 'medium', 'high', 'xhigh', 'max'];

export const TOOL_PRESETS = ['shell', 'read_file', 'write_file', 'edit_file', 'list_dir', 'search', 'web_search', 'web_fetch'];

export type LiveStatusTone = 'working' | 'waiting_approval' | 'paused' | 'idle';

export function liveStatusOf(bot: Pick<BotInfo, 'live_status' | 'enabled'>): LiveStatusTone {
  const status = (bot.live_status ?? '').toLowerCase();
  if (status === 'working' || status === 'waiting_approval' || status === 'paused' || status === 'idle') {
    return status;
  }
  return bot.enabled === false ? 'paused' : 'idle';
}

export function liveStatusLabel(status: LiveStatusTone): string {
  switch (status) {
    case 'working':
      return 'Working';
    case 'waiting_approval':
      return 'Needs approval';
    case 'paused':
      return 'Paused';
    default:
      return 'Idle';
  }
}

/** Compact schedule text for roster badges (`@daily`, `every 6h`, `Manual`). */
export function scheduleBadgeLabel(spec?: string | null): string {
  const trimmed = (spec ?? '').trim();
  if (!trimmed) return 'Manual';
  if (trimmed === '0 9 * * *') return '@daily 9:00';
  return trimmed;
}

export function relativeTime(value?: string | null): string {
  if (!value) return '';
  const then = Date.parse(value);
  if (Number.isNaN(then)) return '';
  const diff = Math.max(0, Date.now() - then);
  const mins = Math.floor(diff / 60_000);
  if (mins < 1) return 'now';
  if (mins < 60) return `${mins}m`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}h`;
  const days = Math.floor(hours / 24);
  if (days < 30) return `${days}d`;
  return `${Math.floor(days / 30)}mo`;
}

export function displayHandle(bot: Pick<BotInfo, 'handle' | 'name'>): string {
  const handle = (bot.handle ?? '').trim();
  if (handle) return `@${handle.replace(/^@/, '')}`;
  return `@${(bot.name ?? 'bot').toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '') || 'bot'}`;
}

export function inboxKindLabel(kind: string): string {
  switch (kind) {
    case 'report':
      return 'Report';
    case 'error':
      return 'Error';
    case 'approval':
      return 'Approval';
    case 'alert':
      return 'Alert';
    default:
      return kind || 'Update';
  }
}

export function inboxKindColor(kind: string): string {
  switch (kind) {
    case 'error':
      return 'var(--diff-del-text)';
    case 'approval':
      return '#b45309';
    case 'report':
      return 'var(--diff-add-text)';
    default:
      return 'var(--text-secondary)';
  }
}

export function inboxKindBg(kind: string): string {
  switch (kind) {
    case 'error':
      return 'var(--diff-del-bg)';
    case 'approval':
      return 'rgba(180, 83, 9, 0.14)';
    case 'report':
      return 'var(--accent-soft)';
    default:
      return 'var(--surface-active)';
  }
}
