import { useEffect, useMemo, useState } from 'react';
import {
  Bell,
  Brain,
  Check,
  History,
  Loader2,
  Monitor,
  RefreshCw,
  SlidersHorizontal,
  Trash2,
  X,
} from 'lucide-react';
import { api, type BotActivity, type BotInfo, type BotMemory } from '../api';
import {
  AVATAR_PRESETS,
  REASONING_EFFORTS,
  SCHEDULE_PRESETS,
  TOOL_PRESETS,
} from './botUtils';

export type InspectorTab = 'equipment' | 'activity' | 'memory';

interface Props {
  bot: BotInfo;
  onClose: () => void;
  onUpdated: (bot: BotInfo) => void;
  onDeleted: (id: string) => void;
}

interface EquipmentForm {
  name: string;
  handle: string;
  avatar: string;
  schedule_spec: string;
  workspace: string;
  model_override: string;
  reasoning_effort: string;
  allow_computer_use: boolean;
  notify_on_complete: boolean;
  notify_on_approval: boolean;
  instructions: string;
  enabled_tools: string[];
}

function toForm(bot: BotInfo): EquipmentForm {
  return {
    name: bot.name,
    handle: bot.handle ?? '',
    avatar: bot.avatar || '🤖',
    schedule_spec: bot.schedule_spec ?? '',
    workspace: bot.workspace ?? '',
    model_override: bot.model_override ?? '',
    reasoning_effort: bot.reasoning_effort ?? '',
    allow_computer_use: bot.allow_computer_use,
    notify_on_complete: bot.notify_on_complete,
    notify_on_approval: bot.notify_on_approval,
    instructions: bot.instructions ?? '',
    enabled_tools: Array.isArray(bot.enabled_tools) ? bot.enabled_tools : [],
  };
}

const TABS: Array<{ id: InspectorTab; label: string; icon: typeof SlidersHorizontal }> = [
  { id: 'equipment', label: 'Equipment', icon: SlidersHorizontal },
  { id: 'activity', label: 'Activity', icon: History },
  { id: 'memory', label: 'Memory', icon: Brain },
];

const spinStyle = { animation: 'zf-spin 1s linear infinite' } as const;

export function BotInspectorDrawer({ bot, onClose, onUpdated, onDeleted }: Props) {
  const [tab, setTab] = useState<InspectorTab>('equipment');
  const [form, setForm] = useState<EquipmentForm>(() => toForm(bot));
  const [saving, setSaving] = useState(false);
  const [savedFlash, setSavedFlash] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);

  const [activity, setActivity] = useState<BotActivity[]>([]);
  const [memories, setMemories] = useState<BotMemory[]>([]);
  const [dataLoading, setDataLoading] = useState(false);

  useEffect(() => {
    setForm(toForm(bot));
    setError(null);
    setSavedFlash(false);
  }, [bot.id, bot.updated_at]);

  const loadActivity = async () => {
    try {
      const res = await api.botActivity(bot.id);
      setActivity(res.activity ?? []);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const loadMemories = async () => {
    try {
      const res = await api.botMemories(bot.memory_namespace || bot.id);
      setMemories(res.memories ?? []);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const refreshData = async () => {
    setDataLoading(true);
    setError(null);
    try {
      await Promise.all([loadActivity(), loadMemories()]);
    } finally {
      setDataLoading(false);
    }
  };

  useEffect(() => {
    void refreshData();
    // Refresh when the bot switches or a run finishes (updated_at changes).
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [bot.id]);

  const setField = <K extends keyof EquipmentForm>(key: K, value: EquipmentForm[K]) =>
    setForm((prev) => ({ ...prev, [key]: value }));

  const toggleTool = (tool: string) => {
    setForm((prev) => {
      const has = prev.enabled_tools.includes(tool);
      return {
        ...prev,
        enabled_tools: has
          ? prev.enabled_tools.filter((t) => t !== tool)
          : [...prev.enabled_tools, tool],
      };
    });
  };

  const save = async () => {
    if (!form.name.trim() || saving) return;
    setSaving(true);
    setError(null);
    try {
      const updated = await api.updateBot(bot.id, {
        name: form.name.trim(),
        handle: form.handle.trim(),
        avatar: form.avatar.trim() || '🤖',
        schedule_spec: form.schedule_spec.trim() || null,
        workspace: form.workspace.trim() || null,
        model_override: form.model_override.trim() || null,
        reasoning_effort: form.reasoning_effort.trim() || null,
        allow_computer_use: form.allow_computer_use,
        notify_on_complete: form.notify_on_complete,
        notify_on_approval: form.notify_on_approval,
        instructions: form.instructions,
        enabled_tools: form.enabled_tools,
      } as Partial<BotInfo>);
      onUpdated(updated);
      setSavedFlash(true);
      window.setTimeout(() => setSavedFlash(false), 1600);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const remove = async () => {
    if (deleting) return;
    const ok = window.confirm(`Delete bot "${bot.name}"? This cannot be undone.`);
    if (!ok) return;
    setDeleting(true);
    setError(null);
    try {
      await api.deleteBot(bot.id);
      onDeleted(bot.id);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setDeleting(false);
    }
  };

  const effortOptions = useMemo(() => {
    const base = [...REASONING_EFFORTS];
    if (form.reasoning_effort && !base.includes(form.reasoning_effort)) {
      base.push(form.reasoning_effort);
    }
    return ['', ...base];
  }, [form.reasoning_effort]);

  return (
    <aside className="zf-bot-inspector" aria-label="Bot inspector">
      <div className="zf-bot-inspector-head">
        <div className="zf-bot-inspector-title">
          <span className="zf-bot-avatar sm">{bot.avatar || '🤖'}</span>
          <div style={{ minWidth: 0 }}>
            <div className="zf-bot-inspector-name">{bot.name}</div>
            <div className="zf-bot-inspector-handle">
              @{(bot.handle || bot.name || 'bot').replace(/^@/, '')}
            </div>
          </div>
        </div>
        <button type="button" className="zf-icon-btn" onClick={onClose} aria-label="Close inspector">
          <X size={16} />
        </button>
      </div>

      <div className="zf-bot-inspector-tabs" role="tablist">
        {TABS.map(({ id, label, icon: Icon }) => (
          <button
            key={id}
            type="button"
            role="tab"
            aria-selected={tab === id}
            className={`zf-bot-inspector-tab${tab === id ? ' active' : ''}`}
            onClick={() => setTab(id)}
          >
            <Icon size={13} />
            {label}
          </button>
        ))}
      </div>

      <div className="zf-bot-inspector-body">
        {error && <div className="zf-bot-error">{error}</div>}

        {tab === 'equipment' && (
          <>
            <div className="zf-bot-section-label">Identity</div>
            <div className="zf-field" style={{ marginBottom: 8 }}>
              <label>Name</label>
              <input value={form.name} onChange={(e) => setField('name', e.target.value)} />
            </div>
            <div className="zf-field" style={{ marginBottom: 8 }}>
              <label>Handle</label>
              <input
                value={form.handle}
                onChange={(e) => setField('handle', e.target.value)}
                placeholder="auto from name"
              />
            </div>
            <div className="zf-field" style={{ marginBottom: 10 }}>
              <label>Avatar</label>
              <div className="zf-bot-avatar-picker compact">
                {AVATAR_PRESETS.map((emoji) => (
                  <button
                    key={emoji}
                    type="button"
                    className={`zf-bot-avatar-option${form.avatar === emoji ? ' active' : ''}`}
                    onClick={() => setField('avatar', emoji)}
                  >
                    {emoji}
                  </button>
                ))}
                <input
                  className="zf-bot-avatar-custom"
                  value={form.avatar}
                  onChange={(e) => setField('avatar', e.target.value)}
                  maxLength={4}
                  aria-label="Custom avatar"
                />
              </div>
            </div>

            <div className="zf-bot-section-label">Schedule &amp; workspace</div>
            <div className="zf-field" style={{ marginBottom: 8 }}>
              <label>Schedule</label>
              <input
                value={form.schedule_spec}
                onChange={(e) => setField('schedule_spec', e.target.value)}
                placeholder="@daily · every 1h · 0 9 * * *"
              />
              <div className="zf-bot-sched-pills tight">
                {SCHEDULE_PRESETS.slice(0, 5).map((preset) => (
                  <button
                    key={preset.spec}
                    type="button"
                    className={`zf-bot-sched-pill${form.schedule_spec === preset.spec ? ' active' : ''}`}
                    onClick={() => setField('schedule_spec', preset.spec)}
                  >
                    {preset.label}
                  </button>
                ))}
              </div>
            </div>
            <div className="zf-field" style={{ marginBottom: 10 }}>
              <label>Workspace</label>
              <input
                value={form.workspace}
                onChange={(e) => setField('workspace', e.target.value)}
                placeholder="Current workspace"
              />
            </div>

            <div className="zf-bot-section-label">Model</div>
            <div className="zf-field" style={{ marginBottom: 8 }}>
              <label>Model override</label>
              <input
                value={form.model_override}
                onChange={(e) => setField('model_override', e.target.value)}
                placeholder="Use server default"
              />
            </div>
            <div className="zf-field" style={{ marginBottom: 10 }}>
              <label>Reasoning effort</label>
              <select
                value={form.reasoning_effort}
                onChange={(e) => setField('reasoning_effort', e.target.value)}
                style={{ cursor: 'pointer' }}
              >
                {effortOptions.map((effort) => (
                  <option key={effort || 'default'} value={effort}>
                    {effort || 'Default'}
                  </option>
                ))}
              </select>
            </div>

            <div className="zf-bot-section-label">Capabilities</div>
            <label className="zf-bot-toggle-row">
              <span className="zf-bot-toggle-icon">
                <Monitor size={14} />
              </span>
              <span style={{ flex: 1 }}>
                <span style={{ fontWeight: 550 }}>Computer use</span>
                <span className="zf-bot-optin-sub">Inspect and act on the desktop</span>
              </span>
              <input
                type="checkbox"
                className="zf-bot-checkbox"
                checked={form.allow_computer_use}
                onChange={(e) => setField('allow_computer_use', e.target.checked)}
              />
            </label>

            <div className="zf-bot-section-label" style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
              <Bell size={12} /> Notifications
            </div>
            <label className="zf-bot-toggle-row">
              <span style={{ flex: 1, fontSize: 12.5 }}>Notify on complete</span>
              <input
                type="checkbox"
                className="zf-bot-checkbox"
                checked={form.notify_on_complete}
                onChange={(e) => setField('notify_on_complete', e.target.checked)}
              />
            </label>
            <label className="zf-bot-toggle-row">
              <span style={{ flex: 1, fontSize: 12.5 }}>Notify on approval</span>
              <input
                type="checkbox"
                className="zf-bot-checkbox"
                checked={form.notify_on_approval}
                onChange={(e) => setField('notify_on_approval', e.target.checked)}
              />
            </label>

            <div className="zf-bot-section-label">Tools</div>
            <div className="zf-bot-tool-pills">
              {TOOL_PRESETS.map((tool) => {
                const active = form.enabled_tools.includes(tool);
                return (
                  <button
                    key={tool}
                    type="button"
                    className={`zf-bot-tool-pill${active ? ' active' : ''}`}
                    onClick={() => toggleTool(tool)}
                  >
                    {active && <Check size={11} />}
                    {tool}
                  </button>
                );
              })}
            </div>

            <div className="zf-bot-section-label">Instructions</div>
            <div className="zf-field" style={{ marginBottom: 10 }}>
              <textarea
                rows={6}
                value={form.instructions}
                onChange={(e) => setField('instructions', e.target.value)}
                placeholder="Standing brief for this bot…"
              />
            </div>

            <div className="zf-bot-inspector-actions">
              <button
                type="button"
                className="zf-btn primary"
                disabled={!form.name.trim() || saving}
                onClick={() => void save()}
                style={{ flex: 1, justifyContent: 'center' }}
              >
                {saving ? (
                  <Loader2 size={13} style={spinStyle} />
                ) : savedFlash ? (
                  <Check size={13} />
                ) : null}
                {saving ? 'Saving…' : savedFlash ? 'Saved' : 'Save Changes'}
              </button>
            </div>
            <button
              type="button"
              className="zf-bot-danger-btn"
              disabled={deleting}
              onClick={() => void remove()}
            >
              <Trash2 size={13} />
              {deleting ? 'Deleting…' : 'Delete Bot'}
            </button>
          </>
        )}

        {tab === 'activity' && (
          <>
            <div className="zf-bot-section-head">
              <span className="zf-bot-section-label" style={{ margin: 0 }}>
                Run history ({activity.length})
              </span>
              <button
                type="button"
                className="zf-icon-btn"
                style={{ width: 24, height: 24 }}
                onClick={() => void refreshData()}
                aria-label="Refresh activity"
              >
                <RefreshCw size={12} style={dataLoading ? spinStyle : undefined} />
              </button>
            </div>
            {activity.length === 0 ? (
              <div className="zf-bot-empty-note">No activity recorded yet.</div>
            ) : (
              <div className="zf-bot-list">
                {activity.map((act) => {
                  const cls =
                    act.status === 'completed'
                      ? 'ok'
                      : act.status === 'running'
                        ? 'busy'
                        : act.status === 'failed'
                          ? 'err'
                          : 'muted';
                  return (
                    <div key={act.id} className="zf-bot-list-card">
                      <div className="zf-bot-list-row">
                        <span className={`zf-bot-pill ${cls}`}>{act.status}</span>
                        <span className="zf-bot-muted">{act.trigger}</span>
                        <span className="zf-bot-muted" style={{ marginLeft: 'auto', fontSize: 10.5 }}>
                          {act.started_at}
                        </span>
                      </div>
                      {act.summary && <div className="zf-bot-list-text">{act.summary}</div>}
                      {act.error && (
                        <div className="zf-bot-list-text" style={{ color: 'var(--diff-del-text)' }}>
                          {act.error}
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            )}
          </>
        )}

        {tab === 'memory' && (
          <>
            <div className="zf-bot-section-head">
              <span className="zf-bot-section-label" style={{ margin: 0 }}>
                Long-term memory ({memories.length})
              </span>
              <button
                type="button"
                className="zf-icon-btn"
                style={{ width: 24, height: 24 }}
                onClick={() => void refreshData()}
                aria-label="Refresh memories"
              >
                <RefreshCw size={12} style={dataLoading ? spinStyle : undefined} />
              </button>
            </div>
            <div className="zf-bot-mem-ns">
              namespace · {bot.memory_namespace || bot.id}
            </div>
            {memories.length === 0 ? (
              <div className="zf-bot-empty-note">No memories stored yet.</div>
            ) : (
              <div className="zf-bot-list">
                {memories.map((mem) => (
                  <div key={mem.id} className="zf-bot-list-card">
                    <div className="zf-bot-list-text">{mem.text}</div>
                    <div style={{ display: 'flex', gap: 5, flexWrap: 'wrap', marginTop: 6 }}>
                      {mem.scope && <span className="zf-ext-tag">{mem.scope}</span>}
                      {mem.tags?.map((tag) => (
                        <span className="zf-ext-tag" key={tag}>
                          #{tag}
                        </span>
                      ))}
                    </div>
                  </div>
                ))}
              </div>
            )}
          </>
        )}
      </div>
    </aside>
  );
}

export default BotInspectorDrawer;
