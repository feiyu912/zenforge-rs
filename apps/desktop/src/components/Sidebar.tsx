import { useEffect, useMemo, useRef, useState } from 'react';
import {
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  Clock,
  Folder,
  FolderOpen,
  MessageSquare,
  Monitor,
  Puzzle,
  Search,
  Settings,
  Trash2,
  Users,
  X,
} from 'lucide-react';
import { api, type RunSummary, type WorkspaceBrowse } from '../api';

export type NavSection = 'chat' | 'computer' | 'automations' | 'teams' | 'extensions';

interface Props {
  section: NavSection;
  onSection: (section: NavSection) => void;
  onOpenSettings: () => void;
  onNewConversation: () => void;
  runs: RunSummary[];
  activeRunId: string | null;
  streamingRunId: string | null;
  onSelectRun: (runId: string) => void;
  collapsed?: boolean;
  onToggleCollapse?: () => void;
  activeWorkspace: string;
  knownWorkspaces: string[];
  onWorkspaceChange: (workspace: string) => void;
  width?: number;
  /** Whether the mobile conversation drawer is open (ignored on desktop). */
  mobileOpen?: boolean;
  onMobileClose?: () => void;
  botUnreadCount?: number;
  onDeleteRun?: (runId: string) => void | Promise<void>;
}

function basename(path: string): string {
  const cleaned = path.replace(/[\\/]+$/, '');
  const parts = cleaned.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? path;
}

function relativeTime(value?: string | null): string {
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

export function Sidebar({
  section,
  onSection,
  onOpenSettings,
  onNewConversation,
  runs,
  activeRunId,
  streamingRunId,
  onSelectRun,
  collapsed = false,
  onToggleCollapse,
  activeWorkspace,
  knownWorkspaces,
  onWorkspaceChange,
  width = 264,
  mobileOpen = false,
  onMobileClose,
  botUnreadCount = 0,
  onDeleteRun,
}: Props) {
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  useEffect(() => {
    if (!confirmDeleteId) return;
    const timer = window.setTimeout(() => setConfirmDeleteId(null), 3000);
    return () => window.clearTimeout(timer);
  }, [confirmDeleteId]);
  const [searchOpen, setSearchOpen] = useState(false);
  const [query, setQuery] = useState('');
  const searchRef = useRef<HTMLInputElement>(null);
  const [collapsedGroups, setCollapsedGroups] = useState<Record<string, boolean>>({});

  const toggleGroup = (name: string) => {
    setCollapsedGroups((prev) => ({ ...prev, [name]: !prev[name] }));
  };

  const [wsOpen, setWsOpen] = useState(false);
  const [browserOpen, setBrowserOpen] = useState(false);
  const [browse, setBrowse] = useState<WorkspaceBrowse | null>(null);
  const [browseError, setBrowseError] = useState<string | null>(null);
  const [browsing, setBrowsing] = useState(false);
  const [pathDraft, setPathDraft] = useState('');
  const wsRef = useRef<HTMLDivElement>(null);

  const DRIVES_ROOT = '__drives__';

  const toggleSearch = () => {
    setSearchOpen((open) => {
      if (open) setQuery('');
      return !open;
    });
  };

  useEffect(() => {
    if (searchOpen) searchRef.current?.focus();
  }, [searchOpen]);

  useEffect(() => {
    setPathDraft(browse?.current ?? '');
  }, [browse?.current]);

  useEffect(() => {
    if (!wsOpen) return;
    const onDown = (ev: MouseEvent) => {
      if (wsRef.current && !wsRef.current.contains(ev.target as Node)) setWsOpen(false);
    };
    document.addEventListener('mousedown', onDown);
    return () => document.removeEventListener('mousedown', onDown);
  }, [wsOpen]);

  const loadBrowse = async (path?: string) => {
    setBrowsing(true);
    setBrowseError(null);
    try {
      setBrowse(await api.browseWorkspaces(path));
    } catch (err) {
      setBrowseError(err instanceof Error ? err.message : String(err));
    } finally {
      setBrowsing(false);
    }
  };

  const openBrowser = () => {
    setWsOpen(false);
    setBrowserOpen(true);
    void loadBrowse(activeWorkspace || undefined);
  };

  const chooseWorkspace = (path: string) => {
    onWorkspaceChange(path);
    setBrowserOpen(false);
    setBrowse(null);
  };

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return runs;
    return runs.filter(
      (r) =>
        r.title.toLowerCase().includes(q) ||
        (r.workspace_name ?? '').toLowerCase().includes(q) ||
        (r.workspace ?? '').toLowerCase().includes(q),
    );
  }, [runs, query]);

  const grouped = useMemo(() => {
    const map = new Map<string, RunSummary[]>();
    for (const run of filtered) {
      const name = run.workspace_name || (run.workspace ? basename(run.workspace) : 'Workspace');
      const list = map.get(name);
      if (list) list.push(run);
      else map.set(name, [run]);
    }
    return Array.from(map.entries());
  }, [filtered]);

  const navItems: Array<{ id: NavSection; label: string; icon: typeof MessageSquare }> = [
    { id: 'chat', label: 'Chat', icon: MessageSquare },
    { id: 'computer', label: 'ZenPilot', icon: Monitor },
    { id: 'automations', label: 'Automations', icon: Clock },
    { id: 'teams', label: 'Teams', icon: Users },
    { id: 'extensions', label: 'Extensions', icon: Puzzle },
  ];

  return (
    <div
      className={`zf-sidebar-shell${mobileOpen ? ' mobile-open' : ''}`}
      style={{
        display: 'flex',
        height: '100%',
        background: 'var(--sidebar-bg)',
        flexShrink: 0,
      }}
    >
      <div className="zf-rail">
        {collapsed && (
          <button
            type="button"
            className="zf-rail-btn"
            onClick={onToggleCollapse}
            title="Expand sidebar (⌘B)"
            aria-label="Expand sidebar"
          >
            <ChevronRight size={18} strokeWidth={1.8} />
          </button>
        )}
        {navItems.map(({ id, label, icon: Icon }) => {
          const showBadge = id === 'automations' && botUnreadCount > 0;
          return (
            <button
              key={id}
              type="button"
              className={`zf-rail-btn${section === id ? ' active' : ''}`}
              onClick={() => {
                if (id === 'chat' && collapsed) {
                  onToggleCollapse?.();
                }
                onSection(id);
              }}
              title={showBadge ? `${label} (${botUnreadCount} unread)` : label}
              aria-label={showBadge ? `${label}, ${botUnreadCount} unread` : label}
            >
              <Icon size={18} strokeWidth={1.8} />
              {showBadge && <span className="zf-rail-badge">{botUnreadCount > 99 ? '99+' : botUnreadCount}</span>}
              <span className="zf-rail-label">{label}</span>
            </button>
          );
        })}
        <div className="zf-rail-spacer" />
        <button
          type="button"
          className="zf-rail-btn"
          onClick={onOpenSettings}
          title="Settings"
          aria-label="Settings"
        >
          <Settings size={18} strokeWidth={1.8} />
          <span className="zf-rail-label">Settings</span>
        </button>
      </div>

      {!collapsed && (
        <aside
          className="zf-sidebar"
          style={{
            width,
            borderRight: 'none',
            background: 'transparent',
            display: 'flex',
            flexDirection: 'column',
            flex: '0 0 auto',
          }}
        >
          <div
            style={{
              display: 'flex',
              alignItems: 'center',
              gap: 6,
              padding: '12px 12px 8px',
            }}
          >
            <button
              type="button"
              className="zf-icon-btn zf-mobile-only"
              onClick={onMobileClose}
              title="Close conversations"
              aria-label="Close conversations"
            >
              <X size={16} />
            </button>
            <button
              type="button"
              className="zf-icon-btn zf-desktop-only"
              onClick={onToggleCollapse}
              title="Collapse sidebar"
              aria-label="Collapse sidebar"
            >
              <ChevronLeft size={16} />
            </button>
            <div style={{ flex: 1 }} />
            <button
              type="button"
              className={`zf-icon-btn${searchOpen ? ' active' : ''}`}
              onClick={toggleSearch}
              title="Search conversations"
              aria-label="Search conversations"
            >
              <Search size={16} />
            </button>
          </div>

          {searchOpen && (
            <div style={{ padding: '0 12px 8px' }}>
              <div
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: 6,
                  padding: '6px 8px',
                  borderRadius: 8,
                  border: '1px solid var(--border-color)',
                  background: 'var(--surface-bg)',
                }}
              >
                <Search size={14} color="var(--text-muted)" />
                <input
                  ref={searchRef}
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  placeholder="Search conversations…"
                  style={{
                    flex: 1,
                    minWidth: 0,
                    border: 'none',
                    outline: 'none',
                    background: 'transparent',
                    fontSize: 12.5,
                  }}
                />
                {query && (
                  <button type="button" className="zf-icon-btn" style={{ width: 22, height: 22 }} onClick={() => setQuery('')}>
                    <X size={13} />
                  </button>
                )}
              </div>
            </div>
          )}

          <div style={{ padding: '0 12px 8px' }}>
            <button
              type="button"
              className="zf-btn primary"
              style={{ width: '100%', justifyContent: 'center' }}
              onClick={onNewConversation}
            >
              + New Conversation
            </button>
          </div>

          <div ref={wsRef} style={{ position: 'relative', padding: '0 12px 8px' }}>
            <button
              type="button"
              onClick={() => setWsOpen((v) => !v)}
              style={{
                width: '100%',
                display: 'flex',
                alignItems: 'center',
                gap: 6,
                padding: '7px 9px',
                borderRadius: 9,
                border: '1px solid var(--border-color)',
                background: 'var(--surface-bg)',
                fontSize: 12.5,
                color: 'var(--text-primary)',
                textAlign: 'left',
              }}
              title={activeWorkspace || 'Select workspace'}
            >
              <Folder size={15} color="var(--accent)" />
              <span style={{ flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', fontWeight: 500 }}>
                {activeWorkspace ? basename(activeWorkspace) : 'No workspace'}
              </span>
              <ChevronDown size={14} color="var(--text-muted)" />
            </button>

            {wsOpen && (
              <div
                style={{
                  position: 'absolute',
                  zIndex: 40,
                  left: 12,
                  right: 12,
                  top: 'calc(100% - 2px)',
                  background: 'var(--canvas-bg)',
                  border: '1px solid var(--border-color)',
                  borderRadius: 10,
                  boxShadow: 'var(--shadow-pop)',
                  padding: 6,
                  display: 'flex',
                  flexDirection: 'column',
                  gap: 2,
                  maxHeight: 280,
                  overflowY: 'auto',
                }}
              >
                {knownWorkspaces.length === 0 && (
                  <div style={{ fontSize: 12, color: 'var(--text-muted)', padding: '6px 8px' }}>
                    No recent workspaces
                  </div>
                )}
                {knownWorkspaces.map((path) => {
                  const active = path === activeWorkspace;
                  return (
                    <button
                      key={path}
                      type="button"
                      onClick={() => {
                        chooseWorkspace(path);
                        setWsOpen(false);
                      }}
                      style={{
                        textAlign: 'left',
                        padding: '6px 8px',
                        borderRadius: 7,
                        display: 'flex',
                        alignItems: 'center',
                        gap: 7,
                        background: active ? 'var(--surface-active)' : undefined,
                        fontSize: 12.5,
                      }}
                      onMouseEnter={(e) => {
                        if (!active) e.currentTarget.style.background = 'var(--surface-hover)';
                      }}
                      onMouseLeave={(e) => {
                        if (!active) e.currentTarget.style.background = '';
                      }}
                      title={path}
                    >
                      <Folder size={14} color={active ? 'var(--accent)' : 'var(--text-muted)'} />
                      <span style={{ flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                        {basename(path)}
                      </span>
                    </button>
                  );
                })}
                <div style={{ height: 1, background: 'var(--border-color)', margin: '4px 0' }} />
                <button
                  type="button"
                  onClick={openBrowser}
                  style={{
                    textAlign: 'left',
                    padding: '6px 8px',
                    borderRadius: 7,
                    display: 'flex',
                    alignItems: 'center',
                    gap: 7,
                    fontSize: 12.5,
                    color: 'var(--accent)',
                    fontWeight: 500,
                  }}
                >
                  <FolderOpen size={14} />
                  Browse Folder…
                </button>
              </div>
            )}
          </div>

          <div className="zf-sidebar-list" style={{ paddingTop: 0 }}>
            {grouped.length === 0 && (
              <div style={{ fontSize: 12, color: 'var(--text-muted)', padding: '10px 10px' }}>
                {query ? 'No matching conversations' : 'No conversations yet'}
              </div>
            )}
            {grouped.map(([workspaceName, items]) => {
              const isCollapsed = !!collapsedGroups[workspaceName];
              return (
              <div key={workspaceName} style={{ display: 'flex', flexDirection: 'column', gap: 2, marginBottom: 8 }}>
                <button
                  type="button"
                  onClick={() => toggleGroup(workspaceName)}
                  aria-expanded={!isCollapsed}
                  title={isCollapsed ? `Expand ${workspaceName}` : `Collapse ${workspaceName}`}
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    gap: 6,
                    width: '100%',
                    textAlign: 'left',
                    padding: '6px 8px 4px',
                    borderRadius: 7,
                    fontSize: 11,
                    fontWeight: 600,
                    letterSpacing: '0.04em',
                    textTransform: 'uppercase',
                    color: 'var(--text-muted)',
                    cursor: 'pointer',
                    userSelect: 'none',
                  }}
                  onMouseEnter={(e) => {
                    e.currentTarget.style.background = 'var(--surface-hover)';
                  }}
                  onMouseLeave={(e) => {
                    e.currentTarget.style.background = '';
                  }}
                >
                  {isCollapsed ? <ChevronRight size={12} /> : <ChevronDown size={12} />}
                  <Folder size={12} />
                  <span style={{ flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                    {workspaceName}
                  </span>
                  <span style={{ fontSize: 10.5, opacity: 0.75, flexShrink: 0 }}>{items.length}</span>
                </button>
                {!isCollapsed && items.map((run) => {
                  const active = run.run_id === activeRunId;
                  const live = run.run_id === streamingRunId;
                  const confirming = confirmDeleteId === run.run_id;
                  return (
                    <div
                      key={run.run_id}
                      className={`zf-sidebar-row${confirming ? ' confirming' : ''}`}
                      style={{ position: 'relative', display: 'flex' }}
                    >
                      <button
                        type="button"
                        className={`zf-sidebar-item${active ? ' active' : ''}`}
                        style={{ flex: 1, minWidth: 0 }}
                        onClick={() => {
                          setConfirmDeleteId(null);
                          onSelectRun(run.run_id);
                        }}
                        title={run.title}
                      >
                        <span style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                          {live && (
                            <span
                              style={{
                                width: 7,
                                height: 7,
                                borderRadius: '50%',
                                background: '#22c55e',
                                flexShrink: 0,
                                boxShadow: '0 0 0 3px rgba(34, 197, 94, 0.18)',
                              }}
                            />
                          )}
                          <span className="zf-sidebar-item-title" style={{ flex: 1 }}>{run.title || 'Untitled'}</span>
                          {run.updated_at && (
                            <span className="zf-sidebar-item-time">
                              {relativeTime(run.updated_at)}
                            </span>
                          )}
                        </span>
                        <span className="zf-sidebar-item-meta">{run.status}</span>
                      </button>
                      {onDeleteRun && (confirming ? (
                        <button
                          type="button"
                          className="zf-sidebar-delete-confirm"
                          onClick={(e) => {
                            e.stopPropagation();
                            setConfirmDeleteId(null);
                            void onDeleteRun(run.run_id);
                          }}
                          title="Confirm delete"
                          aria-label={`Confirm delete ${run.title || 'Untitled'}`}
                        >
                          Delete?
                        </button>
                      ) : (
                        <button
                          type="button"
                          className="zf-sidebar-delete"
                          onClick={(e) => {
                            e.stopPropagation();
                            setConfirmDeleteId(run.run_id);
                          }}
                          title="Delete conversation"
                          aria-label={`Delete ${run.title || 'Untitled'}`}
                        >
                          <Trash2 size={13} strokeWidth={1.8} />
                        </button>
                      ))}
                    </div>
                  );
                })}
              </div>
              );
            })}
          </div>
        </aside>
      )}

      {browserOpen && (
        <div className="zf-modal-backdrop" onClick={() => setBrowserOpen(false)}>
          <div
            className="zf-modal"
            style={{ width: 620, height: 'auto', maxHeight: 560, display: 'flex', flexDirection: 'column' }}
            onClick={(e) => e.stopPropagation()}
          >
            <div
              style={{
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                padding: '14px 18px 10px',
                borderBottom: '1px solid var(--border-color)',
              }}
            >
              <div style={{ fontWeight: 650, fontSize: 15 }}>Choose Workspace</div>
              <button type="button" className="zf-icon-btn" onClick={() => setBrowserOpen(false)} aria-label="Close">
                <X size={16} />
              </button>
            </div>

            <div style={{ padding: '12px 18px', display: 'flex', flexDirection: 'column', gap: 10, overflowY: 'auto', flex: 1 }}>
              <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                <button
                  type="button"
                  className="zf-icon-btn"
                  disabled={!browse?.parent}
                  onClick={() => browse?.parent && void loadBrowse(browse.parent)}
                  title="Up one level"
                >
                  <ChevronLeft size={16} />
                </button>
                <input
                  type="text"
                  value={pathDraft}
                  onChange={(e) => setPathDraft(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') {
                      e.preventDefault();
                      const target = pathDraft.trim();
                      if (target) void loadBrowse(target);
                    }
                  }}
                  spellCheck={false}
                  placeholder="…"
                  title={browse ? (browse.current === DRIVES_ROOT ? 'This PC (Drives)' : browse.current) : ''}
                  style={{
                    flex: 1,
                    minWidth: 0,
                    padding: '6px 10px',
                    borderRadius: 8,
                    background: 'var(--surface-bg)',
                    border: '1px solid var(--border-color)',
                    fontSize: 12.5,
                    color: 'var(--text-primary)',
                  }}
                />
                <button
                  type="button"
                  className="zf-btn"
                  disabled={!pathDraft.trim() || browsing}
                  onClick={() => {
                    const target = pathDraft.trim();
                    if (target) void loadBrowse(target);
                  }}
                >
                  Go
                </button>
              </div>

              {browse && browse.recent.length > 0 && (
                <div>
                  <div style={{ fontSize: 11, fontWeight: 600, color: 'var(--text-muted)', marginBottom: 4 }}>RECENT</div>
                  <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
                    {browse.recent.map((path) => (
                      <button
                        key={path}
                        type="button"
                        className="zf-btn"
                        style={{ fontSize: 11.5, padding: '4px 9px' }}
                        onClick={() => chooseWorkspace(path)}
                        title={path}
                      >
                        <Folder size={13} />
                        {basename(path)}
                      </button>
                    ))}
                  </div>
                </div>
              )}

              {browseError && (
                <div style={{ fontSize: 12.5, color: 'var(--diff-del-text)' }}>{browseError}</div>
              )}

              <div
                style={{
                  border: '1px solid var(--border-color)',
                  borderRadius: 10,
                  background: 'var(--surface-bg)',
                  overflow: 'hidden',
                  maxHeight: 260,
                  overflowY: 'auto',
                }}
              >
                {browsing && (
                  <div style={{ padding: '10px 12px', fontSize: 12.5, color: 'var(--text-muted)' }}>Loading…</div>
                )}
                {!browsing && browse && browse.dirs.length === 0 && (
                  <div style={{ padding: '10px 12px', fontSize: 12.5, color: 'var(--text-muted)' }}>No subfolders</div>
                )}
                {!browsing &&
                  browse?.dirs.map((dir) => (
                    <div
                      key={dir.path}
                      style={{
                        display: 'flex',
                        alignItems: 'center',
                        gap: 8,
                        padding: '8px 12px',
                        borderBottom: '1px solid var(--border-color)',
                      }}
                    >
                      <Folder size={15} color="var(--accent)" />
                      <button
                        type="button"
                        style={{ flex: 1, textAlign: 'left', fontSize: 13 }}
                        onClick={() => void loadBrowse(dir.path)}
                        title={dir.path}
                      >
                        {dir.name}
                      </button>
                      <button type="button" className="zf-btn" style={{ padding: '3px 9px', fontSize: 11.5 }} onClick={() => void loadBrowse(dir.path)}>
                        Open
                      </button>
                    </div>
                  ))}
              </div>
            </div>

            <div
              style={{
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: 10,
                padding: '10px 18px 14px',
                borderTop: '1px solid var(--border-color)',
              }}
            >
              <span style={{ fontSize: 12, color: 'var(--text-muted)', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                {browse ? (browse.current === DRIVES_ROOT ? 'This PC (Drives)' : browse.current) : ''}
              </span>
              <div style={{ display: 'flex', gap: 8, flexShrink: 0 }}>
                <button type="button" className="zf-btn" onClick={() => setBrowserOpen(false)}>
                  Cancel
                </button>
                <button
                  type="button"
                  className="zf-btn primary"
                  disabled={
                    browsing ||
                    (!(browse?.current && browse.current !== DRIVES_ROOT) &&
                      !pathDraft.trim())
                  }
                  onClick={() => {
                    const typed = pathDraft.trim();
                    const target =
                      typed && typed !== DRIVES_ROOT && typed !== 'This PC (Drives)'
                        ? typed
                        : browse?.current && browse.current !== DRIVES_ROOT
                          ? browse.current
                          : '';
                    if (target) chooseWorkspace(target);
                  }}
                >
                  <ChevronRight size={14} />
                  Select Folder
                </button>
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

export default Sidebar;
