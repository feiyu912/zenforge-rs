import { useCallback, useEffect, useRef, useState } from 'react';
import { api, type McpServerInfo, type RegistryServerItem } from '../api';

interface McpRegistryPanelProps {
  /** Reloads the installed MCP server list in the parent view. */
  onImported: () => void | Promise<void>;
  /** Names already installed, compared case-insensitively. */
  installedNames?: Set<string>;
}

type Feedback = { kind: 'ok' | 'error'; message: string } | null;

const itemKey = (item: RegistryServerItem) => `${item.name}@${item.version}`;
const canInstall = (item: RegistryServerItem) => Boolean(item.install_command?.trim());

function repoHost(url: string): string {
  try {
    return new URL(url).hostname.replace(/^www\./, '');
  } catch {
    return url;
  }
}

function FeedbackBanner({ feedback }: { feedback: Feedback }) {
  if (!feedback) return null;
  const ok = feedback.kind === 'ok';
  return (
    <div
      style={{
        padding: '8px 12px',
        borderRadius: 10,
        fontSize: 12,
        marginBottom: 12,
        border: `1px solid ${ok ? 'var(--accent)' : 'var(--diff-del-text)'}`,
        background: ok ? 'var(--accent-soft)' : 'var(--diff-del-bg)',
        color: ok ? 'var(--accent)' : 'var(--diff-del-text)',
      }}
    >
      {feedback.message}
    </div>
  );
}

function QuickImportCard({ onImported }: { onImported: () => void | Promise<void> }) {
  const [open, setOpen] = useState(false);
  const [raw, setRaw] = useState('');
  const [importing, setImporting] = useState(false);
  const [feedback, setFeedback] = useState<Feedback>(null);

  const runImport = async () => {
    if (!raw.trim() || importing) return;
    setImporting(true);
    setFeedback(null);
    try {
      const res = await api.importMcp(raw);
      const count = res.count ?? (res.imported ?? []).length;
      const names = (res.imported ?? []).map((s) => s.name).join(', ');
      setFeedback({ kind: 'ok', message: `Imported ${count} server${count === 1 ? '' : 's'}${names ? `: ${names}` : ''}` });
      setRaw('');
      await onImported();
    } catch (err) {
      setFeedback({ kind: 'error', message: err instanceof Error ? err.message : String(err) });
    } finally {
      setImporting(false);
    }
  };

  return (
    <div className={`zf-ext-card${open ? ' is-open' : ''}`} style={{ padding: '12px 16px', gap: 0 }}>
      <button
        onClick={() => setOpen((v) => !v)}
        className="zf-ext-name"
        style={{
          width: '100%',
          textAlign: 'left',
          background: 'transparent',
          minWidth: 0,
        }}
      >
        <span
          style={{
            display: 'inline-flex',
            transform: open ? 'rotate(90deg)' : 'none',
            transition: 'transform 120ms ease',
            color: 'var(--text-muted)',
            flex: '0 0 auto',
          }}
        >
          ▸
        </span>
        <span className="zf-ext-title">Quick Import</span>
        <span className="zf-ext-tag" style={{ marginLeft: 'auto' }}>
          Paste JSON / npx / uvx
        </span>
      </button>
      {open && (
        <div style={{ paddingTop: 12, display: 'flex', flexDirection: 'column', gap: 10 }}>
          <div className="zf-field" style={{ marginBottom: 0 }}>
            <label>MCP config JSON (Claude / Cursor style) or a shell command</label>
            <textarea
              rows={5}
              value={raw}
              onChange={(e) => setRaw(e.target.value)}
              spellCheck={false}
              placeholder={'{"mcpServers": {"github": {"command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"]}}}\n\nor:  npx -y @upstash/context7-mcp\nor:  uvx mcp-server-fetch'}
              style={{ fontFamily: '"SF Mono", ui-monospace, monospace', fontSize: 12, resize: 'vertical' }}
            />
          </div>
          <div className="zf-ext-actions" style={{ paddingTop: 0 }}>
            <button className="zf-ext-btn primary" style={{ marginLeft: 0 }} disabled={!raw.trim() || importing} onClick={() => void runImport()}>
              {importing ? 'Importing…' : 'Import'}
            </button>
            {raw && (
              <button className="zf-ext-btn" style={{ marginLeft: 0 }} disabled={importing} onClick={() => { setRaw(''); setFeedback(null); }}>
                Clear
              </button>
            )}
          </div>
          <FeedbackBanner feedback={feedback} />
        </div>
      )}
    </div>
  );
}

function RegistryCard({
  item,
  installed,
  expanded,
  installing,
  envDrafts,
  onToggleEnv,
  onEnvChange,
  onInstall,
}: {
  item: RegistryServerItem;
  installed: boolean;
  expanded: boolean;
  installing: boolean;
  envDrafts: Record<string, string>;
  onToggleEnv: () => void;
  onEnvChange: (name: string, value: string) => void;
  onInstall: () => void;
}) {
  const key = itemKey(item);
  const missingEnv = item.required_env.some((name) => !(envDrafts[`${key}:${name}`] ?? '').trim());
  return (
    <div className={`zf-ext-card${expanded ? ' is-open' : ''}`}>
      <div className="zf-ext-name">
        <span className="zf-ext-title">{item.title || item.name}</span>
        <span className="zf-ext-tag" style={{ marginLeft: 'auto' }}>
          {item.registry_type}
          {item.version ? ` · v${item.version}` : ''}
        </span>
        {installed ? (
          <span className="zf-ext-tag accent">Installed</span>
        ) : !canInstall(item) ? (
          <span className="zf-ext-tag">Remote only</span>
        ) : expanded ? (
          <button className="zf-ext-btn" disabled={installing} onClick={onToggleEnv}>
            Cancel
          </button>
        ) : (
          <button className="zf-ext-btn primary" disabled={installing} onClick={onToggleEnv}>
            {installing ? 'Installing…' : 'Install'}
          </button>
        )}
      </div>
      {item.title && item.title !== item.name && (
        <div className="zf-ext-cmd">{item.name}</div>
      )}
      {item.description && <div className="zf-ext-desc">{item.description}</div>}
      {(item.repository_url || item.required_env.length > 0) && (
        <div className="zf-ext-meta">
          {item.required_env.length > 0 ? (
            <span style={{ minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
              Needs {item.required_env.join(', ')}
            </span>
          ) : null}
          {item.repository_url && (
            <a
              className="zf-ext-host"
              href={item.repository_url}
              target="_blank"
              rel="noreferrer noopener"
              onClick={(e) => e.stopPropagation()}
            >
              {repoHost(item.repository_url)} ↗
            </a>
          )}
        </div>
      )}
      {expanded && (
        <div className="zf-ext-drawer">
          <div className="zf-ext-drawer-note">Enter the required environment variable{missingEnv ? '' : 's'} — stored locally on this device.</div>
          {item.required_env.map((name) => (
            <label key={name}>
              <span>{name}</span>
              <input
                type="password"
                autoComplete="off"
                value={envDrafts[`${key}:${name}`] ?? ''}
                onChange={(e) => onEnvChange(name, e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !installing && !missingEnv) {
                    e.preventDefault();
                    onInstall();
                  }
                  if (e.key === 'Escape' && !installing) {
                    e.preventDefault();
                    onToggleEnv();
                  }
                }}
                placeholder={`Paste ${name}`}
              />
            </label>
          ))}
          <div className="zf-ext-drawer-actions">
            <button className="zf-ext-btn primary" style={{ marginLeft: 0 }} disabled={installing || missingEnv} onClick={onInstall}>
              {installing ? 'Installing…' : 'Save & Install'}
            </button>
            <button className="zf-ext-btn" style={{ marginLeft: 0 }} disabled={installing} onClick={onToggleEnv}>
              Cancel
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

export function McpRegistryPanel({ onImported, installedNames }: McpRegistryPanelProps) {
  const [query, setQuery] = useState('');
  /** Last submitted query; null until the user searches or browses. */
  const [submitted, setSubmitted] = useState<string | null>(null);
  const [items, setItems] = useState<RegistryServerItem[]>([]);
  const [loading, setLoading] = useState(false);
  const [hasSearched, setHasSearched] = useState(false);
  const [offline, setOffline] = useState(false);
  const [offlineError, setOfflineError] = useState<string | null>(null);
  const [expandedKey, setExpandedKey] = useState<string | null>(null);
  const [envDrafts, setEnvDrafts] = useState<Record<string, string>>({});
  const [installingKey, setInstallingKey] = useState<string | null>(null);
  const [feedback, setFeedback] = useState<Feedback>(null);
  const requestSeq = useRef(0);

  const search = useCallback(async (q: string) => {
    const trimmed = q.trim();
    const seq = ++requestSeq.current;
    setSubmitted(trimmed);
    setHasSearched(true);
    setLoading(true);
    setOfflineError(null);
    setFeedback(null);
    setExpandedKey(null);
    try {
      const res = await api.mcpRegistry(trimmed);
      if (seq !== requestSeq.current) return;
      setItems(res.servers ?? []);
      setOffline(Boolean(res.offline));
      setOfflineError(res.offline ? res.error ?? null : null);
    } catch (err) {
      if (seq !== requestSeq.current) return;
      setItems([]);
      setOffline(true);
      setOfflineError(err instanceof Error ? err.message : String(err));
    } finally {
      if (seq === requestSeq.current) setLoading(false);
    }
  }, []);

  /** Collapse search results back to the hint state. */
  const clearResults = () => {
    requestSeq.current += 1;
    setQuery('');
    setSubmitted(null);
    setHasSearched(false);
    setItems([]);
    setLoading(false);
    setOffline(false);
    setOfflineError(null);
    setExpandedKey(null);
    setFeedback(null);
  };

  // Invalidate any in-flight request when the panel unmounts.
  useEffect(() => () => { requestSeq.current += 1; }, []);

  const isInstalled = (item: RegistryServerItem) =>
    Boolean(installedNames?.has(item.title.toLowerCase())) || Boolean(installedNames?.has(item.name.toLowerCase()));

  const install = async (item: RegistryServerItem, key: string) => {
    if (!item.install_command) return;
    const env: Record<string, string> = {};
    for (const name of item.required_env) {
      const value = (envDrafts[`${key}:${name}`] ?? '').trim();
      if (!value) {
        setFeedback({ kind: 'error', message: `${name} is required to install ${item.title}` });
        return;
      }
      env[name] = value;
    }
    setInstallingKey(key);
    setFeedback(null);
    try {
      const entry: McpServerInfo = await api.addMcpServer({
        name: item.title || item.name,
        command: item.install_command,
        args: item.install_args ?? [],
        env,
      });
      setExpandedKey(null);
      setFeedback({ kind: 'ok', message: `Installed ${entry.name}${item.version ? ` v${item.version}` : ''}` });
      await onImported();
    } catch (err) {
      setFeedback({ kind: 'error', message: err instanceof Error ? err.message : String(err) });
    } finally {
      setInstallingKey(null);
    }
  };

  const clickInstall = (item: RegistryServerItem) => {
    const key = itemKey(item);
    if (!canInstall(item)) return;
    if (item.required_env.length > 0 && expandedKey !== key) {
      setExpandedKey(key);
      return;
    }
    void install(item, key);
  };

  const showHint = !hasSearched;

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 12, minWidth: 0 }}>
      <div className="zf-ext-section-head">
        <h2 className="zf-ext-section-title">Official MCP Registry</h2>
        <span className="zf-ext-section-hint">
          Search 1,000+ community servers
        </span>
        <form
          onSubmit={(e) => { e.preventDefault(); void search(query); }}
          style={{ display: 'flex', gap: 6, flex: '1 1 240px', minWidth: 0, maxWidth: 460, marginLeft: 'auto' }}
        >
          <input
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search registry servers…"
            aria-label="Search official MCP Registry"
            style={{
              flex: 1,
              minWidth: 0,
              height: 32,
              padding: '0 10px',
              borderRadius: 8,
              border: '1px solid var(--border-color)',
              background: 'var(--surface-bg)',
              fontSize: 12.5,
              outline: 'none',
            }}
          />
          <button className="zf-ext-btn primary" style={{ marginLeft: 0 }} type="submit" disabled={loading}>
            {loading ? '…' : 'Search'}
          </button>
          {!showHint && (
            <button className="zf-ext-btn" style={{ marginLeft: 0 }} type="button" onClick={clearResults}>
              Clear
            </button>
          )}
        </form>
      </div>

      {offline && (
        <FeedbackBanner
          feedback={{
            kind: 'error',
            message: `Public MCP registry is unreachable right now. You can still paste a config or command below and click Import${offlineError ? ` (${offlineError})` : '.'}`,
          }}
        />
      )}
      <FeedbackBanner feedback={feedback} />

      {showHint ? (
        <div
          className="zf-ext-card"
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: 12,
            flexWrap: 'wrap',
          }}
        >
          <div style={{ minWidth: 0, flex: '1 1 260px' }}>
            <div style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>
              Search 1,000+ servers in the official MCP Registry, or pick a
              curated server above.
            </div>
            <div style={{ fontSize: 11.5, color: 'var(--text-muted)', marginTop: 2 }}>
              Try “github”, “postgres”, “browser”, “slack”… or browse what&apos;s newest.
            </div>
          </div>
          <button
            className="zf-ext-btn"
            style={{ marginLeft: 0 }}
            type="button"
            disabled={loading}
            onClick={() => void search('')}
          >
            {loading ? 'Loading…' : 'Browse latest'}
          </button>
        </div>
      ) : loading && items.length === 0 ? (
        <p style={{ color: 'var(--text-secondary)' }}>Loading registry servers…</p>
      ) : (
        <>
          {submitted === '' && !loading && items.length > 0 && (
            <div style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
              Latest additions to the registry
            </div>
          )}
          {items.length > 0 && (
            <div className="zf-grid-2">
              {items.map((item) => {
                const key = itemKey(item);
                const installing = installingKey === key;
                return (
                  <RegistryCard
                    key={key}
                    item={item}
                    installed={isInstalled(item)}
                    expanded={expandedKey === key}
                    installing={installing}
                    envDrafts={envDrafts}
                    onToggleEnv={() => (expandedKey === key ? setExpandedKey(null) : clickInstall(item))}
                    onEnvChange={(name, value) => setEnvDrafts((prev) => ({ ...prev, [`${key}:${name}`]: value }))}
                    onInstall={() => void install(item, key)}
                  />
                );
              })}
            </div>
          )}
          {!loading && items.length === 0 && !offline && (
            <p className="zf-ext-empty">
              {submitted ? `No registry servers match “${submitted}”.` : 'No servers returned by the public MCP registry.'}
            </p>
          )}
        </>
      )}
      <QuickImportCard onImported={onImported} />
    </div>
  );
}

export default McpRegistryPanel;
