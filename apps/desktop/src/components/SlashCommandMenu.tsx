import {
  BookOpen,
  Globe,
  HelpCircle,
  MessageSquareText,
  Minimize2,
  Save,
  Search,
  Shield,
  Target,
  Users,
  Clock,
} from 'lucide-react';
import type { CSSProperties } from 'react';
import type { SkillInfo } from '../api';

export interface SlashCommand {
  /** Command including the leading slash, e.g. `/compact`. */
  name: string;
  description: string;
  /** Icon component rendered on the left. */
  icon: React.ComponentType<{ size?: number; color?: string; style?: CSSProperties }>;
  /** When true, picking the command runs an action immediately instead of
   * inserting text into the composer. */
  immediate?: boolean;
  /** Category label rendered at the right edge of the row. */
  kind: 'action' | 'mode' | 'skill';
}

export const BUILTIN_COMMANDS: SlashCommand[] = [
  { name: '/compact', description: 'Compact the conversation now', icon: Minimize2, immediate: true, kind: 'action' },
  { name: '/save-bot', description: 'Save this conversation as a reusable Bot Routine', icon: Save, immediate: true, kind: 'action' },
  { name: '/plan', description: 'Make a careful step-by-step plan before executing', icon: BookOpen, kind: 'mode' },
  { name: '/goal', description: 'Run autonomously until the goal is completely finished', icon: Target, kind: 'mode' },
  { name: '/teamwork', description: 'Invoke a multi-agent Team DAG for complex work', icon: Users, kind: 'mode' },
  { name: '/schedule', description: 'Create a scheduled or always-on Bot from this instruction', icon: Clock, kind: 'mode' },
  { name: '/browser', description: 'Use web search, fetch, or browser tools for web tasks', icon: Globe, kind: 'mode' },
  { name: '/review', description: 'Review current workspace git diff for bugs and improvements', icon: Search, kind: 'mode' },
  { name: '/grill-me', description: 'Interview me with clarifying questions before acting', icon: HelpCircle, kind: 'mode' },
  { name: '/btw', description: 'Ask a quick side question without derailing the main task', icon: MessageSquareText, kind: 'mode' },
];

export interface SlashMenuItem {
  key: string;
  name: string;
  description: string;
  icon: React.ComponentType<{ size?: number; color?: string; style?: CSSProperties }>;
  immediate: boolean;
  kind: 'action' | 'mode' | 'skill';
}

/** Filters the built-in commands plus installed skills by the typed prefix
 * (the text after `/`). */
export function filterSlashItems(prefix: string, skills: SkillInfo[]): SlashMenuItem[] {
  const q = prefix.trim().toLowerCase();
  const builtins: SlashMenuItem[] = BUILTIN_COMMANDS.filter((c) =>
    c.name.slice(1).toLowerCase().startsWith(q),
  ).map((c) => ({
    key: c.name,
    name: c.name,
    description: c.description,
    icon: c.icon,
    immediate: Boolean(c.immediate),
    kind: c.kind,
  }));

  const skillItems: SlashMenuItem[] = (skills ?? [])
    .filter((s) => s.name && s.name.toLowerCase().startsWith(q))
    .map((s) => ({
      key: `skill:${s.name}`,
      name: `/${s.name}`,
      description: s.description || 'Installed skill',
      icon: Shield,
      immediate: false,
      kind: 'skill' as const,
    }));

  const overrides = skillItems.filter((s) => builtins.some((b) => b.name === s.name));
  const seen = new Set(overrides.map((s) => s.name));
  return [...builtins.filter((b) => !seen.has(b.name)), ...skillItems];
}

export function SlashCommandMenu({
  items,
  activeIndex,
  onHover,
  onPick,
  emptyHint,
}: {
  items: SlashMenuItem[];
  activeIndex: number;
  onHover: (index: number) => void;
  onPick: (item: SlashMenuItem) => void;
  emptyHint?: string;
}) {
  if (items.length === 0) {
    if (!emptyHint) return null;
    return (
      <div
        style={{
          position: 'absolute',
          zIndex: 50,
          left: 12,
          bottom: 'calc(100% + 8px)',
          minWidth: 240,
          padding: '10px 12px',
          borderRadius: 12,
          border: '1px solid var(--border-color)',
          background: 'var(--canvas-bg)',
          boxShadow: 'var(--shadow-pop)',
          fontSize: 12,
          color: 'var(--text-muted)',
        }}
      >
        {emptyHint}
      </div>
    );
  }
  return (
    <div
      role="listbox"
      aria-label="Slash commands"
      style={{
        position: 'absolute',
        zIndex: 50,
        left: 12,
        bottom: 'calc(100% + 8px)',
        width: 'min(420px, calc(100% - 24px))',
        maxHeight: 320,
        overflowY: 'auto',
        background: 'var(--canvas-bg)',
        border: '1px solid var(--border-color)',
        borderRadius: 14,
        boxShadow: 'var(--shadow-pop)',
        padding: 6,
        display: 'flex',
        flexDirection: 'column',
        gap: 1,
      }}
    >
      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          gap: 6,
          padding: '4px 8px 6px',
          fontSize: 10.5,
          fontWeight: 650,
          letterSpacing: '0.05em',
          textTransform: 'uppercase',
          color: 'var(--text-muted)',
        }}
      >
        <span>Commands</span>
        <span style={{ flex: 1 }} />
        <span style={{ fontWeight: 500, letterSpacing: 0, textTransform: 'none' }}>↑↓ navigate · Enter select · Esc close</span>
      </div>
      {items.map((item, i) => {
        const active = i === activeIndex;
        const Icon = item.icon;
        return (
          <button
            key={item.key}
            type="button"
            role="option"
            aria-selected={active}
            onMouseEnter={() => onHover(i)}
            onMouseDown={(e) => e.preventDefault()}
            onClick={() => onPick(item)}
            style={{
              display: 'flex',
              alignItems: 'center',
              gap: 9,
              textAlign: 'left',
              padding: '7px 8px',
              borderRadius: 9,
              border: 'none',
              background: active ? 'var(--surface-active)' : 'transparent',
              cursor: 'pointer',
              color: 'var(--text-primary)',
            }}
          >
            <span
              style={{
                width: 26,
                height: 26,
                borderRadius: 8,
                display: 'grid',
                placeItems: 'center',
                background: 'var(--surface-bg)',
                border: '1px solid var(--border-color)',
                flexShrink: 0,
                color: active ? 'var(--accent)' : 'var(--text-secondary)',
              }}
            >
              <Icon size={14} />
            </span>
            <span style={{ display: 'flex', flexDirection: 'column', minWidth: 0, flex: 1 }}>
              <span style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                <span style={{ fontSize: 12.5, fontWeight: 650, color: 'var(--text-primary)' }}>
                  {item.name}
                </span>
                {item.kind === 'skill' && (
                  <span
                    style={{
                      fontSize: 9.5,
                      fontWeight: 650,
                      textTransform: 'uppercase',
                      letterSpacing: '0.04em',
                      padding: '1px 5px',
                      borderRadius: 999,
                      background: 'var(--accent-soft)',
                      color: 'var(--accent)',
                    }}
                  >
                    skill
                  </span>
                )}
              </span>
              <span
                style={{
                  fontSize: 11.5,
                  color: 'var(--text-muted)',
                  overflow: 'hidden',
                  textOverflow: 'ellipsis',
                  whiteSpace: 'nowrap',
                }}
              >
                {item.description}
              </span>
            </span>
            {item.immediate && (
              <span
                style={{
                  fontSize: 10,
                  fontWeight: 600,
                  color: 'var(--text-muted)',
                  flexShrink: 0,
                }}
              >
                run
              </span>
            )}
          </button>
        );
      })}
    </div>
  );
}
