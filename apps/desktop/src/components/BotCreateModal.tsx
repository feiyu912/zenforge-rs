import { useEffect, useMemo, useState } from 'react';
import {
  Bot,
  Check,
  Loader2,
  Monitor,
  Sparkles,
  Wand2,
  X,
} from 'lucide-react';
import {
  api,
  type BotInfo,
  type BotTemplate,
  type ParsedBotDraft,
} from '../api';
import { AVATAR_PRESETS, SCHEDULE_PRESETS } from './botUtils';

interface Props {
  open: boolean;
  onClose: () => void;
  onCreated: (bot: BotInfo) => void;
  defaultWorkspace?: string;
  /** Prefills the form (e.g. a routine draft distilled from a finished run). */
  initialDraft?: ParsedBotDraft | null;
}

interface CreateForm {
  name: string;
  handle: string;
  avatar: string;
  description: string;
  instructions: string;
  schedule_spec: string;
  workspace: string;
  allow_computer_use: boolean;
}

const EMPTY_CREATE: CreateForm = {
  name: '',
  handle: '',
  avatar: '🤖',
  description: '',
  instructions: '',
  schedule_spec: '',
  workspace: '',
  allow_computer_use: false,
};

const NL_EXAMPLES = [
  '每天早上9点检查当前工作区 git 状态并总结',
  'every 30m monitor https://example.com',
  'hourly desktop screenshot check',
];

const spinStyle = { animation: 'zf-spin 1s linear infinite' } as const;

export function BotCreateModal({ open, onClose, onCreated, defaultWorkspace, initialDraft }: Props) {
  const [form, setForm] = useState<CreateForm>(EMPTY_CREATE);
  const [nlPrompt, setNlPrompt] = useState('');
  const [parsing, setParsing] = useState(false);
  const [parsed, setParsed] = useState(false);
  const [templates, setTemplates] = useState<BotTemplate[]>([]);
  const [activeTemplate, setActiveTemplate] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open) return;
    const base: CreateForm = {
      ...EMPTY_CREATE,
      workspace: defaultWorkspace ?? '',
      allow_computer_use: false,
    };
    const next = initialDraft
      ? {
          ...base,
          name: initialDraft.name,
          handle: initialDraft.handle,
          avatar: initialDraft.avatar || '🤖',
          description: initialDraft.description,
          instructions: initialDraft.instructions,
          schedule_spec: initialDraft.schedule_spec ?? '',
          workspace: initialDraft.workspace ?? base.workspace,
          allow_computer_use: initialDraft.allow_computer_use,
        }
      : base;
    setForm(next);
    setNlPrompt('');
    setParsed(Boolean(initialDraft));
    setActiveTemplate(null);
    setError(null);
    let cancelled = false;
    api
      .botTemplates()
      .then((res) => {
        if (!cancelled) setTemplates(res.templates ?? []);
      })
      .catch(() => {
        /* templates are optional */
      });
    return () => {
      cancelled = true;
    };
  }, [open, defaultWorkspace, initialDraft]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, onClose]);

  const setField = <K extends keyof CreateForm>(key: K, value: CreateForm[K]) =>
    setForm((prev) => ({ ...prev, [key]: value }));

  const applyTemplate = (template: BotTemplate) => {
    setActiveTemplate(template.id);
    setParsed(false);
    setForm((prev) => ({
      ...prev,
      name: template.name,
      handle: template.handle,
      avatar: template.avatar || '🤖',
      description: template.description,
      instructions: template.instructions,
      schedule_spec: template.schedule_spec ?? '',
      allow_computer_use: template.allow_computer_use,
    }));
  };

  const applyDraft = (draft: ParsedBotDraft) => {
    setForm((prev) => ({
      ...prev,
      name: draft.name,
      handle: draft.handle,
      avatar: draft.avatar || prev.avatar || '🤖',
      description: draft.description,
      instructions: draft.instructions,
      schedule_spec: draft.schedule_spec ?? '',
      allow_computer_use: draft.allow_computer_use,
    }));
  };

  const generate = async () => {
    const prompt = nlPrompt.trim();
    if (!prompt || parsing) return;
    setParsing(true);
    setError(null);
    try {
      const draft = await api.parseNaturalBot(prompt);
      applyDraft(draft);
      setParsed(true);
      setActiveTemplate(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setParsing(false);
    }
  };

  const create = async () => {
    if (!form.name.trim() || saving) return;
    setSaving(true);
    setError(null);
    try {
      const payload: Partial<BotInfo> = {
        name: form.name.trim(),
        handle: form.handle.trim() || undefined,
        avatar: form.avatar.trim() || '🤖',
        description: form.description.trim(),
        instructions: form.instructions,
        schedule_spec: form.schedule_spec.trim() || null,
        workspace: form.workspace.trim() || null,
        allow_computer_use: form.allow_computer_use,
      };
      const bot = await api.createBot(payload);
      onCreated(bot);
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const templatePills = useMemo(() => templates, [templates]);

  if (!open) return null;

  return (
    <div className="zf-modal-backdrop" onClick={onClose}>
      <div
        className="zf-bot-modal"
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-modal="true"
        aria-label="Create bot"
      >
        <div className="zf-bot-modal-head">
          <div style={{ display: 'flex', alignItems: 'center', gap: 9 }}>
            <div className="zf-bot-modal-icon">
              <Bot size={16} />
            </div>
            <div>
              <div style={{ fontSize: 15, fontWeight: 650, letterSpacing: '-0.01em' }}>
                New Coworker Bot
              </div>
              <div style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                Describe the routine in plain language, or start from a template.
              </div>
            </div>
          </div>
          <button
            type="button"
            className="zf-icon-btn"
            onClick={onClose}
            aria-label="Close"
          >
            <X size={16} />
          </button>
        </div>

        <div className="zf-bot-modal-body">
          {/* Natural language generator */}
          <div className="zf-bot-nl-card">
            <div className="zf-bot-nl-title">
              <Sparkles size={13} />
              Natural language generator
            </div>
            <div className="zf-bot-nl-row">
              <input
                className="zf-bot-nl-input"
                value={nlPrompt}
                onChange={(e) => setNlPrompt(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !e.nativeEvent.isComposing) {
                    e.preventDefault();
                    void generate();
                  }
                }}
                placeholder="Each morning at 9, check this workspace’s git status and summarize it…"
              />
              <button
                type="button"
                className="zf-btn primary"
                disabled={!nlPrompt.trim() || parsing}
                onClick={() => void generate()}
                style={{ flexShrink: 0 }}
              >
                {parsing ? <Loader2 size={13} style={spinStyle} /> : <Wand2 size={13} />}
                {parsing ? 'Generating…' : 'Generate'}
              </button>
            </div>
            <div className="zf-bot-nl-examples">
              {NL_EXAMPLES.map((example) => (
                <button
                  key={example}
                  type="button"
                  className="zf-bot-nl-example"
                  onClick={() => setNlPrompt(example)}
                  title={example}
                >
                  {example}
                </button>
              ))}
            </div>
            {parsed && (
              <div className="zf-bot-nl-done">
                <Check size={12} /> Draft applied — tweak any field below.
              </div>
            )}
          </div>

          {templatePills.length > 0 && (
            <div className="zf-bot-tpl-row">
              <span className="zf-bot-tpl-label">Starter templates</span>
              <div className="zf-bot-tpl-pills">
                {templatePills.map((template) => {
                  const active = activeTemplate === template.id;
                  return (
                    <button
                      key={template.id}
                      type="button"
                      className={`zf-bot-tpl-pill${active ? ' active' : ''}`}
                      onClick={() => applyTemplate(template)}
                      title={template.description}
                    >
                      <span>{template.avatar || '🤖'}</span>
                      {template.name}
                    </button>
                  );
                })}
              </div>
            </div>
          )}

          <div className="zf-bot-form-grid">
            <div className="zf-field" style={{ marginBottom: 0 }}>
              <label>Name</label>
              <input
                value={form.name}
                onChange={(e) => setField('name', e.target.value)}
                placeholder="e.g. Daily Repo Guardian"
                autoFocus
              />
            </div>
            <div className="zf-field" style={{ marginBottom: 0 }}>
              <label>Handle</label>
              <input
                value={form.handle}
                onChange={(e) => setField('handle', e.target.value)}
                placeholder="auto from name"
              />
            </div>
          </div>

          <div className="zf-field" style={{ marginBottom: 0 }}>
            <label>Avatar</label>
            <div className="zf-bot-avatar-picker">
              {AVATAR_PRESETS.map((emoji) => (
                <button
                  key={emoji}
                  type="button"
                  className={`zf-bot-avatar-option${form.avatar === emoji ? ' active' : ''}`}
                  onClick={() => setField('avatar', emoji)}
                  aria-label={`Avatar ${emoji}`}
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
                placeholder="…"
              />
            </div>
          </div>

          <div className="zf-bot-form-grid">
            <div className="zf-field" style={{ marginBottom: 0 }}>
              <label>Schedule</label>
              <input
                value={form.schedule_spec}
                onChange={(e) => setField('schedule_spec', e.target.value)}
                placeholder="@daily · every 1h · 0 9 * * *"
              />
            </div>
            <div className="zf-field" style={{ marginBottom: 0 }}>
              <label>Workspace (optional)</label>
              <input
                value={form.workspace}
                onChange={(e) => setField('workspace', e.target.value)}
                placeholder="/path/to/workspace"
              />
            </div>
          </div>

          <div className="zf-bot-sched-pills">
            {SCHEDULE_PRESETS.map((preset) => (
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

          <div className="zf-field" style={{ marginBottom: 0 }}>
            <label>Instructions</label>
            <textarea
              rows={5}
              value={form.instructions}
              onChange={(e) => setField('instructions', e.target.value)}
              placeholder="What should this bot do on each run? Its standing brief, tone, and what to report back."
            />
          </div>

          <label className="zf-bot-optin">
            <input
              type="checkbox"
              checked={form.allow_computer_use}
              onChange={(e) => setField('allow_computer_use', e.target.checked)}
            />
            <span className="zf-bot-optin-icon">
              <Monitor size={14} />
            </span>
            <span>
              <span style={{ fontWeight: 550, color: 'var(--text-primary)' }}>Allow computer use</span>
              <span className="zf-bot-optin-sub">
                Let this bot inspect and act on your desktop (asks for approval before risky steps).
              </span>
            </span>
          </label>

          {error && <div className="zf-bot-error">{error}</div>}
        </div>

        <div className="zf-bot-modal-foot">
          <button type="button" className="zf-btn" onClick={onClose} disabled={saving}>
            Cancel
          </button>
          <button
            type="button"
            className="zf-btn primary"
            onClick={() => void create()}
            disabled={!form.name.trim() || saving}
          >
            {saving ? 'Creating…' : 'Create Bot'}
          </button>
        </div>
      </div>
    </div>
  );
}

export default BotCreateModal;
