import { useCallback, useEffect, useState } from 'react';
import {
  Bell,
  BellRing,
  Bot as BotIcon,
  CalendarClock,
  Inbox,
  Plus,
  Sparkles,
} from 'lucide-react';
import {
  api,
  type BotInboxItem,
  type BotInfo,
  type BotTemplate,
  type ParsedBotDraft,
} from '../api';
import BotCreateModal from './BotCreateModal';
import BotInspectorDrawer from './BotInspectorDrawer';
import BotThreadPane from './BotThreadPane';
import {
  displayHandle,
  inboxKindBg,
  inboxKindColor,
  inboxKindLabel,
  liveStatusOf,
  relativeTime,
  scheduleBadgeLabel,
} from './botUtils';

type CenterView = { kind: 'inbox' } | { kind: 'bot'; id: string } | { kind: 'none' };

interface BotsViewProps {
  /** Bot to select as soon as it appears in the roster (e.g. just created from a run). */
  initialBotId?: string | null;
  /** Prefills the create modal (e.g. a routine draft distilled from a run in ChatView). */
  initialDraft?: ParsedBotDraft | null;
  /** Called once the initial bot selection has been applied. */
  onInitialBotConsumed?: () => void;
  /** Called after a bot was created through the modal. */
  onBotCreated?: (bot: BotInfo) => void;
  /** Called when the prefilled create modal is dismissed without creating. */
  onDraftDismissed?: () => void;
}

export function BotsView({
  initialBotId,
  initialDraft,
  onInitialBotConsumed,
  onBotCreated,
  onDraftDismissed,
}: BotsViewProps = {}) {
  const [bots, setBots] = useState<BotInfo[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const [view, setView] = useState<CenterView>(
    initialBotId ? { kind: 'bot', id: initialBotId } : { kind: 'none' },
  );
  const [inspectorOpen, setInspectorOpen] = useState(false);
  const [createOpen, setCreateOpen] = useState<boolean>(Boolean(initialDraft));
  const [draft, setDraft] = useState<ParsedBotDraft | null>(initialDraft ?? null);

  // An external draft arriving while already mounted opens the modal prefilled.
  useEffect(() => {
    if (!initialDraft) return;
    setDraft(initialDraft);
    setCreateOpen(true);
  }, [initialDraft]);

  const [inboxItems, setInboxItems] = useState<BotInboxItem[]>([]);
  const [inboxUnread, setInboxUnread] = useState(0);

  const [templates, setTemplates] = useState<BotTemplate[]>([]);

  const loadBots = useCallback(async () => {
    setError(null);
    try {
      const res = await api.bots();
      setBots(res.bots ?? []);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, []);

  const loadInbox = useCallback(async () => {
    try {
      const res = await api.botsInbox();
      setInboxItems(res.items ?? []);
      setInboxUnread(res.unread_count ?? 0);
    } catch {
      /* best-effort */
    }
  }, []);

  useEffect(() => {
    void loadBots();
    void loadInbox();
    api
      .botTemplates()
      .then((res) => setTemplates(res.templates ?? []))
      .catch(() => {});
  }, [loadBots, loadInbox]);

  useEffect(() => {
    const timer = window.setInterval(() => void loadInbox(), 15000);
    return () => window.clearInterval(timer);
  }, [loadInbox]);

  // When ChatView hands over a freshly created bot id, select it once the
  // roster contains it, then let App clear the one-shot prop.
  useEffect(() => {
    if (!initialBotId || loading) return;
    if (bots.some((b) => b.id === initialBotId)) {
      setView({ kind: 'bot', id: initialBotId });
      setInspectorOpen(false);
      onInitialBotConsumed?.();
    }
  }, [initialBotId, bots, loading, onInitialBotConsumed]);

  // Keep the selected bot in sync when the roster refreshes.
  const selectedBot = bots.find((b) => view.kind === 'bot' && b.id === view.id) ?? null;

  useEffect(() => {
    if (view.kind === 'bot' && !selectedBot && !loading) {
      setView({ kind: 'none' });
      setInspectorOpen(false);
    }
  }, [view, selectedBot, loading]);

  const selectBot = (bot: BotInfo) => {
    setView({ kind: 'bot', id: bot.id });
    setInspectorOpen(false);
    if (bot.unread_count > 0) {
      setBots((prev) => prev.map((b) => (b.id === bot.id ? { ...b, unread_count: 0 } : b)));
      api.markBotRead(bot.id).catch(() => {});
      void loadInbox();
    }
  };

  const openInboxItem = (item: BotInboxItem) => {
    if (!item.read) {
      setInboxItems((prev) => prev.map((it) => (it.id === item.id ? { ...it, read: true } : it)));
      setInboxUnread((n) => Math.max(0, n - 1));
      api.markInboxRead(item.id).catch(() => {});
    }
    const bot = bots.find((b) => b.id === item.bot_id);
    if (bot) selectBot(bot);
  };

  const updateBot = (updated: BotInfo) => {
    setBots((prev) => prev.map((b) => (b.id === updated.id ? { ...b, ...updated } : b)));
  };

  const deleteBot = (id: string) => {
    setBots((prev) => prev.filter((b) => b.id !== id));
    setView({ kind: 'none' });
    setInspectorOpen(false);
  };

  const createBotFromTemplate = async (template: BotTemplate) => {
    setError(null);
    try {
      const created = await api.createBot({
        name: template.name,
        handle: template.handle,
        avatar: template.avatar || '🤖',
        description: template.description,
        instructions: template.instructions,
        schedule_spec: template.schedule_spec ?? null,
        allow_computer_use: template.allow_computer_use,
        notify_on_complete: template.notify_on_complete,
        notify_on_approval: template.notify_on_approval,
      });
      setBots((prev) => [...prev, created]);
      setView({ kind: 'bot', id: created.id });
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const enableNotifications = async () => {
    try {
      if (typeof Notification !== 'undefined' && Notification.permission === 'default') {
        await Notification.requestPermission();
      }
    } catch {
      /* ignore */
    }
  };

  const notifPermission = typeof Notification !== 'undefined' ? Notification.permission : 'denied';

  return (
    <div className="zf-bot-shell">
      <aside className="zf-bot-roster">
        <div className="zf-bot-roster-head">
          <span className="zf-bot-roster-title">Bots</span>
          <div style={{ flex: 1 }} />
          <button
            type="button"
            className={`zf-bot-inbox-pill${view.kind === 'inbox' ? ' active' : ''}`}
            onClick={() => setView({ kind: 'inbox' })}
            title="Proactive inbox"
          >
            <Inbox size={13} />
            Inbox
            {inboxUnread > 0 && <span className="zf-bot-unread">{inboxUnread}</span>}
          </button>
          <button
            type="button"
            className="zf-icon-btn"
            onClick={() => setCreateOpen(true)}
            title="New Bot"
            aria-label="New Bot"
          >
            <Plus size={16} />
          </button>
        </div>

        {error && <div className="zf-bot-error">{error}</div>}

        <div className="zf-bot-roster-list">
          {loading && <div className="zf-bot-empty-note">Loading bots…</div>}
          {!loading && bots.length === 0 && (
            <div className="zf-bot-empty-note">No bots yet — create one below.</div>
          )}
          {bots.map((bot) => {
            const tone = liveStatusOf(bot);
            const active = view.kind === 'bot' && view.id === bot.id;
            return (
              <button
                key={bot.id}
                type="button"
                className={`zf-bot-roster-item${active ? ' active' : ''}`}
                onClick={() => selectBot(bot)}
              >
                <span className="zf-bot-avatar sm">{bot.avatar || '🤖'}</span>
                <span className="zf-bot-roster-meta">
                  <span className="zf-bot-roster-name">
                    <span className={`zf-bot-dot ${tone}`} />
                    {bot.name}
                  </span>
                  <span className="zf-bot-roster-sub">
                    {displayHandle(bot)}
                    <span className="zf-bot-roster-sched">
                      <CalendarClock size={10} /> {scheduleBadgeLabel(bot.schedule_spec)}
                    </span>
                  </span>
                </span>
                {bot.unread_count > 0 && <span className="zf-bot-unread">{bot.unread_count}</span>}
              </button>
            );
          })}
        </div>
      </aside>

      <div className="zf-bot-center">
        {view.kind === 'inbox' && (
          <div className="zf-bot-inbox">
            <div className="zf-bot-inbox-head">
              <div>
                <div className="zf-bot-inbox-title">Proactive Inbox</div>
                <div className="zf-bot-inbox-sub">
                  Reports, errors and approval requests from your bots.
                </div>
              </div>
              {notifPermission === 'default' && (
                <button type="button" className="zf-btn" onClick={() => void enableNotifications()}>
                  <Bell size={13} /> Enable notifications
                </button>
              )}
            </div>
            {inboxItems.length === 0 ? (
              <div className="zf-bot-empty-note" style={{ padding: 20 }}>
                Nothing yet. Bot reports will land here.
              </div>
            ) : (
              <div className="zf-bot-inbox-list">
                {inboxItems.map((item) => (
                  <button
                    key={item.id}
                    type="button"
                    className={`zf-bot-inbox-item${item.read ? '' : ' unread'}`}
                    onClick={() => openInboxItem(item)}
                  >
                    <span className="zf-bot-avatar sm">{item.bot_avatar || '🤖'}</span>
                    <span className="zf-bot-inbox-body">
                      <span className="zf-bot-inbox-row">
                        <span className="zf-bot-inbox-name">{item.bot_name}</span>
                        <span
                          className="zf-bot-pill"
                          style={{ background: inboxKindBg(item.kind), color: inboxKindColor(item.kind) }}
                        >
                          {inboxKindLabel(item.kind)}
                        </span>
                        <span className="zf-bot-inbox-time">{relativeTime(item.created_at)}</span>
                      </span>
                      <span className="zf-bot-inbox-item-title">{item.title}</span>
                      {item.summary && <span className="zf-bot-inbox-summary">{item.summary}</span>}
                    </span>
                    {!item.read && <span className="zf-bot-dot-unread" />}
                  </button>
                ))}
              </div>
            )}
          </div>
        )}

        {view.kind === 'bot' && selectedBot && (
          <BotThreadPane
            bot={selectedBot}
            inspectorOpen={inspectorOpen}
            onToggleInspector={() => setInspectorOpen((v) => !v)}
            onUpdated={updateBot}
          />
        )}

        {view.kind === 'none' && (
          <div className="zf-bot-welcome">
            {bots.length === 0 ? (
              <>
                <div className="zf-bot-welcome-mark">
                  <BotIcon size={26} />
                </div>
                <div className="zf-bot-welcome-title">Create your first coworker bot</div>
                <div className="zf-bot-welcome-sub">
                  Describe a routine in plain language, or start from a template. Bots run on a
                  schedule and report back into this space.
                </div>
                <button type="button" className="zf-btn primary" onClick={() => setCreateOpen(true)}>
                  <Sparkles size={14} /> Describe a bot in plain language
                </button>
                {templates.length > 0 && (
                  <div className="zf-bot-template-grid">
                    {templates.map((template) => (
                      <button
                        key={template.id}
                        type="button"
                        className="zf-bot-template-card"
                        onClick={() => void createBotFromTemplate(template)}
                      >
                        <span className="zf-bot-avatar sm">{template.avatar || '🤖'}</span>
                        <span style={{ minWidth: 0 }}>
                          <span className="zf-bot-template-name">{template.name}</span>
                          <span className="zf-bot-template-desc">{template.description}</span>
                        </span>
                        <span className="zf-bot-roster-sched">
                          <CalendarClock size={10} /> {scheduleBadgeLabel(template.schedule_spec)}
                        </span>
                      </button>
                    ))}
                  </div>
                )}
              </>
            ) : (
              <>
                <div className="zf-bot-welcome-mark">
                  <BellRing size={24} />
                </div>
                <div className="zf-bot-welcome-title">Pick a bot to open its thread</div>
                <div className="zf-bot-welcome-sub">
                  Choose a coworker on the left to message it directly or watch its live progress, or
                  check the Inbox for proactive updates.
                </div>
                <button type="button" className="zf-btn" onClick={() => setView({ kind: 'inbox' })}>
                  <Inbox size={13} /> Open Inbox
                </button>
              </>
            )}
          </div>
        )}
      </div>

      {inspectorOpen && selectedBot && (
        <BotInspectorDrawer
          bot={selectedBot}
          onClose={() => setInspectorOpen(false)}
          onUpdated={updateBot}
          onDeleted={deleteBot}
        />
      )}

      <BotCreateModal
        open={createOpen}
        initialDraft={draft}
        onClose={() => {
          setCreateOpen(false);
          if (draft) onDraftDismissed?.();
          setDraft(null);
        }}
        onCreated={(bot) => {
          setBots((prev) => [...prev, bot]);
          setView({ kind: 'bot', id: bot.id });
          setDraft(null);
          onBotCreated?.(bot);
        }}
      />
    </div>
  );
}

export default BotsView;
