import { useEffect, useState } from 'react';
import {
  api,
  type BotActivity,
  type BotInfo,
  type BotMemory,
} from '../api';

interface BotFormState {
  id?: string;
  name: string;
  description: string;
  instructions: string;
  workspace: string;
  schedule_spec: string;
  timezone: string;
  max_tokens: string;
  max_tool_calls: string;
  max_wall_time_secs: string;
  allow_overlap: boolean;
  enabled: boolean;
}

const EMPTY_FORM: BotFormState = {
  name: '',
  description: '',
  instructions: '',
  workspace: '',
  schedule_spec: '',
  timezone: 'UTC',
  max_tokens: '',
  max_tool_calls: '',
  max_wall_time_secs: '',
  allow_overlap: false,
  enabled: true,
};

function toNumberOrNull(value: string): number | null {
  const trimmed = value.trim();
  if (!trimmed) return null;
  const n = Number(trimmed);
  return Number.isFinite(n) ? n : null;
}

function fromBot(bot: BotInfo): BotFormState {
  return {
    id: bot.id,
    name: bot.name,
    description: bot.description ?? '',
    instructions: bot.instructions ?? '',
    workspace: bot.workspace ?? '',
    schedule_spec: bot.schedule_spec ?? '',
    timezone: bot.timezone || 'UTC',
    max_tokens: bot.max_tokens != null ? String(bot.max_tokens) : '',
    max_tool_calls: bot.max_tool_calls != null ? String(bot.max_tool_calls) : '',
    max_wall_time_secs:
      bot.max_wall_time_secs != null ? String(bot.max_wall_time_secs) : '',
    allow_overlap: bot.allow_overlap,
    enabled: bot.enabled,
  };
}

export function BotsView() {
  const [bots, setBots] = useState<BotInfo[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);

  const [formOpen, setFormOpen] = useState(false);
  const [form, setForm] = useState<BotFormState>(EMPTY_FORM);
  const [saving, setSaving] = useState(false);

  const [drawerBot, setDrawerBot] = useState<BotInfo | null>(null);
  const [activity, setActivity] = useState<BotActivity[]>([]);
  const [memories, setMemories] = useState<BotMemory[]>([]);
  const [drawerLoading, setDrawerLoading] = useState(false);

  const load = async () => {
    setError(null);
    try {
      const res = await api.bots();
      setBots(res.bots ?? []);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  const openCreate = () => {
    setForm(EMPTY_FORM);
    setFormOpen(true);
  };

  const openEdit = (bot: BotInfo) => {
    setForm(fromBot(bot));
    setFormOpen(true);
  };

  const saveBot = async () => {
    if (!form.name.trim()) return;
    setSaving(true);
    setError(null);
    try {
      const payload: Partial<BotInfo> = {
        name: form.name.trim(),
        description: form.description.trim(),
        instructions: form.instructions.trim(),
        workspace: form.workspace.trim() || null,
        schedule_spec: form.schedule_spec.trim() || null,
        timezone: form.timezone.trim() || 'UTC',
        max_tokens: toNumberOrNull(form.max_tokens),
        max_tool_calls: toNumberOrNull(form.max_tool_calls),
        max_wall_time_secs: toNumberOrNull(form.max_wall_time_secs),
        allow_overlap: form.allow_overlap,
        enabled: form.enabled,
      };
      if (form.id) {
        await api.updateBot(form.id, payload);
      } else {
        await api.updateBot('new', payload);
      }
      setFormOpen(false);
      setForm(EMPTY_FORM);
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const toggleBot = async (bot: BotInfo) => {
    setBusyId(bot.id);
    setError(null);
    try {
      const updated = await api.toggleBot(bot.id, !bot.enabled);
      setBots((prev) =>
        prev.map((b) => (b.id === bot.id ? { ...b, ...updated } : b))
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  const runNow = async (bot: BotInfo) => {
    setBusyId(bot.id);
    setError(null);
    try {
      await api.triggerBot(bot.id);
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  const deleteBot = async (bot: BotInfo) => {
    const ok = window.confirm(`Delete bot "${bot.name}"?`);
    if (!ok) return;
    setBusyId(bot.id);
    setError(null);
    try {
      await api.updateBot(bot.id, { enabled: false });
      setBots((prev) => prev.filter((b) => b.id !== bot.id));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  const openDrawer = async (bot: BotInfo) => {
    setDrawerBot(bot);
    setDrawerLoading(true);
    setActivity([]);
    setMemories([]);
    try {
      const [actRes, memRes] = await Promise.all([
        api.botActivity(bot.id),
        api.botMemories(bot.id),
      ]);
      setActivity(actRes.activity ?? []);
      setMemories(memRes.memories ?? []);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setDrawerLoading(false);
    }
  };

  const setField = <K extends keyof BotFormState>(
    key: K,
    value: BotFormState[K]
  ) => setForm((prev) => ({ ...prev, [key]: value }));

  return (
    <div className="zf-page">
      <div className="zf-page-inner">
        <div
          style={{
            display: 'flex',
            alignItems: 'flex-start',
            justifyContent: 'space-between',
            gap: 12,
            marginBottom: 4,
          }}
        >
          <div>
            <h1 className="zf-page-title">Bots &amp; Automations</h1>
            <p className="zf-page-sub" style={{ marginBottom: 14 }}>
              Scheduled agents that run prompts on a cron cadence with budgets
              and persistent memories.
            </p>
          </div>
          <button className="zf-btn primary" onClick={openCreate}>
            + New Bot
          </button>
        </div>

        {error && (
          <div
            style={{
              padding: '10px 12px',
              borderRadius: 10,
              marginBottom: 14,
              border: '1px solid var(--diff-del-text)',
              background: 'var(--diff-del-bg)',
              color: 'var(--diff-del-text)',
            }}
          >
            {error}
          </div>
        )}

        {formOpen && (
          <div className="zf-card" style={{ padding: 16, marginBottom: 16 }}>
            <h2 style={{ fontSize: 14, fontWeight: 600, margin: '0 0 12px' }}>
              {form.id ? 'Edit Bot' : 'Create Bot'}
            </h2>
            <div className="zf-field">
              <label>Name</label>
              <input
                value={form.name}
                onChange={(e) => setField('name', e.target.value)}
                placeholder="e.g. Daily Standup Digest"
              />
            </div>
            <div className="zf-field">
              <label>Description</label>
              <input
                value={form.description}
                onChange={(e) => setField('description', e.target.value)}
                placeholder="Short summary of what this bot does"
              />
            </div>
            <div className="zf-field">
              <label>Prompt / Instructions</label>
              <textarea
                rows={4}
                value={form.instructions}
                onChange={(e) => setField('instructions', e.target.value)}
                placeholder="What should the bot do on each run?"
              />
            </div>
            <div
              style={{
                display: 'grid',
                gridTemplateColumns: 'repeat(2, minmax(0, 1fr))',
                gap: 12,
              }}
            >
              <div className="zf-field">
                <label>Cron Schedule</label>
                <input
                  value={form.schedule_spec}
                  onChange={(e) => setField('schedule_spec', e.target.value)}
                  placeholder="0 9 * * 1-5"
                />
              </div>
              <div className="zf-field">
                <label>Timezone</label>
                <input
                  value={form.timezone}
                  onChange={(e) => setField('timezone', e.target.value)}
                  placeholder="UTC"
                />
              </div>
            </div>
            <div className="zf-field">
              <label>Workspace (optional)</label>
              <input
                value={form.workspace}
                onChange={(e) => setField('workspace', e.target.value)}
                placeholder="/path/to/workspace"
              />
            </div>
            <div
              style={{
                display: 'grid',
                gridTemplateColumns: 'repeat(3, minmax(0, 1fr))',
                gap: 12,
              }}
            >
              <div className="zf-field">
                <label>Max Tokens</label>
                <input
                  type="number"
                  value={form.max_tokens}
                  onChange={(e) => setField('max_tokens', e.target.value)}
                  placeholder="Unlimited"
                />
              </div>
              <div className="zf-field">
                <label>Max Tool Calls</label>
                <input
                  type="number"
                  value={form.max_tool_calls}
                  onChange={(e) => setField('max_tool_calls', e.target.value)}
                  placeholder="Unlimited"
                />
              </div>
              <div className="zf-field">
                <label>Max Wall Time (s)</label>
                <input
                  type="number"
                  value={form.max_wall_time_secs}
                  onChange={(e) =>
                    setField('max_wall_time_secs', e.target.value)
                  }
                  placeholder="Unlimited"
                />
              </div>
            </div>
            <div
              style={{
                display: 'flex',
                alignItems: 'center',
                gap: 18,
                marginBottom: 14,
              }}
            >
              <label
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: 8,
                  fontSize: 12.5,
                  color: 'var(--text-secondary)',
                }}
              >
                <input
                  type="checkbox"
                  checked={form.allow_overlap}
                  onChange={(e) => setField('allow_overlap', e.target.checked)}
                />
                Allow overlapping runs
              </label>
              <label
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: 8,
                  fontSize: 12.5,
                  color: 'var(--text-secondary)',
                }}
              >
                <input
                  type="checkbox"
                  checked={form.enabled}
                  onChange={(e) => setField('enabled', e.target.checked)}
                />
                Enabled
              </label>
            </div>
            <div style={{ display: 'flex', gap: 8 }}>
              <button
                className="zf-btn primary"
                disabled={!form.name.trim() || saving}
                onClick={saveBot}
              >
                {saving ? 'Saving…' : form.id ? 'Save Changes' : 'Create Bot'}
              </button>
              <button className="zf-btn" onClick={() => setFormOpen(false)}>
                Cancel
              </button>
            </div>
          </div>
        )}

        {loading ? (
          <p style={{ color: 'var(--text-secondary)' }}>Loading bots…</p>
        ) : bots.length === 0 ? (
          <div className="zf-ext-card">
            <div className="zf-ext-name">No bots yet</div>
            <div className="zf-ext-desc">
              Create a bot to schedule recurring agent runs with budgets and
              persistent memories.
            </div>
            <div className="zf-ext-actions">
              <button className="zf-btn primary" onClick={openCreate}>
                + New Bot
              </button>
            </div>
          </div>
        ) : (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
            {bots.map((bot) => {
              const busy = busyId === bot.id;
              return (
                <div className="zf-ext-card" key={bot.id}>
                  <div className="zf-ext-name">
                    <span>{bot.name}</span>
                    <span
                      className="zf-ext-tag"
                      style={{
                        color: bot.enabled ? 'var(--accent)' : 'var(--text-muted)',
                        background: bot.enabled
                          ? 'var(--accent-soft)'
                          : 'var(--surface-active)',
                      }}
                    >
                      {bot.enabled ? 'Enabled' : 'Paused'}
                    </span>
                    <span className="zf-ext-tag" style={{ marginLeft: 'auto' }}>
                      {bot.schedule_spec || 'Manual'}
                    </span>
                  </div>
                  {bot.description && (
                    <div className="zf-ext-desc">{bot.description}</div>
                  )}
                  <div
                    style={{
                      fontSize: 11.5,
                      color: 'var(--text-muted)',
                      display: 'flex',
                      flexWrap: 'wrap',
                      gap: 12,
                    }}
                  >
                    <span>tz: {bot.timezone || 'UTC'}</span>
                    {bot.last_scheduled_at && (
                      <span>last: {bot.last_scheduled_at}</span>
                    )}
                    {bot.max_tokens != null && (
                      <span>tokens: {bot.max_tokens}</span>
                    )}
                    {bot.max_tool_calls != null && (
                      <span>tools: {bot.max_tool_calls}</span>
                    )}
                    {bot.max_wall_time_secs != null && (
                      <span>wall: {bot.max_wall_time_secs}s</span>
                    )}
                  </div>

                  <div
                    className="zf-ext-actions"
                    style={{ flexWrap: 'wrap', alignItems: 'center' }}
                  >
                    <button
                      role="switch"
                      aria-checked={bot.enabled}
                      onClick={() => toggleBot(bot)}
                      disabled={busy}
                      title={bot.enabled ? 'Disable bot' : 'Enable bot'}
                      style={{
                        width: 38,
                        height: 22,
                        borderRadius: 999,
                        border: '1px solid var(--border-color)',
                        background: bot.enabled
                          ? 'var(--accent)'
                          : 'var(--surface-active)',
                        position: 'relative',
                        transition: 'background 120ms ease',
                        flex: '0 0 auto',
                      }}
                    >
                      <span
                        style={{
                          position: 'absolute',
                          top: 2,
                          left: bot.enabled ? 18 : 2,
                          width: 16,
                          height: 16,
                          borderRadius: '50%',
                          background: bot.enabled
                            ? 'var(--accent-contrast)'
                            : 'var(--text-secondary)',
                          transition: 'left 120ms ease',
                        }}
                      />
                    </button>
                    <button
                      className="zf-btn primary"
                      disabled={busy}
                      onClick={() => runNow(bot)}
                    >
                      {busy ? 'Working…' : 'Run Now'}
                    </button>
                    <button className="zf-btn" onClick={() => openEdit(bot)}>
                      Edit
                    </button>
                    <button className="zf-btn" onClick={() => openDrawer(bot)}>
                      Activity &amp; Memories
                    </button>
                    <button
                      className="zf-btn"
                      style={{
                        color: 'var(--diff-del-text)',
                        marginLeft: 'auto',
                      }}
                      disabled={busy}
                      onClick={() => deleteBot(bot)}
                    >
                      Delete
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>

      {drawerBot && (
        <div
          className="zf-modal-backdrop"
          onClick={() => setDrawerBot(null)}
        >
          <div
            className="zf-card"
            onClick={(e) => e.stopPropagation()}
            style={{
              width: 520,
              maxWidth: 'calc(100vw - 48px)',
              maxHeight: 'calc(100vh - 80px)',
              overflowY: 'auto',
              padding: 18,
              background: 'var(--canvas-bg)',
              boxShadow: 'var(--shadow-pop)',
            }}
          >
            <div
              style={{
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                marginBottom: 12,
              }}
            >
              <h2 style={{ fontSize: 15, fontWeight: 650, margin: 0 }}>
                {drawerBot.name} — Activity &amp; Memories
              </h2>
              <button
                className="zf-icon-btn"
                onClick={() => setDrawerBot(null)}
                aria-label="Close"
              >
                ✕
              </button>
            </div>

            {drawerLoading ? (
              <p style={{ color: 'var(--text-secondary)' }}>Loading…</p>
            ) : (
              <>
                <h3 style={{ fontSize: 13, fontWeight: 600, margin: '0 0 8px' }}>
                  Activity ({activity.length})
                </h3>
                {activity.length === 0 ? (
                  <p style={{ color: 'var(--text-muted)', fontSize: 12.5 }}>
                    No activity recorded yet.
                  </p>
                ) : (
                  <div
                    style={{
                      display: 'flex',
                      flexDirection: 'column',
                      gap: 8,
                      marginBottom: 16,
                    }}
                  >
                    {activity.map((act) => (
                      <div
                        key={act.id}
                        style={{
                          border: '1px solid var(--border-color)',
                          borderRadius: 10,
                          padding: 10,
                          background: 'var(--surface-bg)',
                        }}
                      >
                        <div
                          style={{
                            display: 'flex',
                            alignItems: 'center',
                            gap: 8,
                            fontSize: 12.5,
                          }}
                        >
                          <span
                            className="zf-card-status"
                            style={{
                              marginLeft: 0,
                              color:
                                act.status === 'error'
                                  ? 'var(--diff-del-text)'
                                  : 'var(--accent)',
                              background:
                                act.status === 'error'
                                  ? 'var(--diff-del-bg)'
                                  : 'var(--accent-soft)',
                            }}
                          >
                            {act.status}
                          </span>
                          <span style={{ color: 'var(--text-muted)' }}>
                            {act.trigger}
                          </span>
                          <span
                            style={{
                              marginLeft: 'auto',
                              color: 'var(--text-muted)',
                              fontSize: 11,
                            }}
                          >
                            {act.started_at}
                          </span>
                        </div>
                        {act.summary && (
                          <div
                            style={{
                              fontSize: 12.5,
                              color: 'var(--text-secondary)',
                              marginTop: 6,
                              whiteSpace: 'pre-wrap',
                            }}
                          >
                            {act.summary}
                          </div>
                        )}
                        {act.error && (
                          <div
                            style={{
                              fontSize: 12.5,
                              color: 'var(--diff-del-text)',
                              marginTop: 6,
                              whiteSpace: 'pre-wrap',
                            }}
                          >
                            {act.error}
                          </div>
                        )}
                      </div>
                    ))}
                  </div>
                )}

                <h3 style={{ fontSize: 13, fontWeight: 600, margin: '0 0 8px' }}>
                  Memories ({memories.length})
                </h3>
                {memories.length === 0 ? (
                  <p style={{ color: 'var(--text-muted)', fontSize: 12.5 }}>
                    No memories stored yet.
                  </p>
                ) : (
                  <div
                    style={{
                      display: 'flex',
                      flexDirection: 'column',
                      gap: 8,
                    }}
                  >
                    {memories.map((mem) => (
                      <div
                        key={mem.id}
                        style={{
                          border: '1px solid var(--border-color)',
                          borderRadius: 10,
                          padding: 10,
                          background: 'var(--surface-bg)',
                        }}
                      >
                        <div style={{ fontSize: 12.5 }}>{mem.text}</div>
                        <div
                          style={{
                            display: 'flex',
                            gap: 6,
                            flexWrap: 'wrap',
                            marginTop: 6,
                          }}
                        >
                          <span className="zf-ext-tag">{mem.scope}</span>
                          <span className="zf-ext-tag">{mem.project}</span>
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
        </div>
      )}
    </div>
  );
}

export default BotsView;
