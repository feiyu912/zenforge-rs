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
        padding: '8px 10px',
        borderRadius: 8,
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
    <div className="zf-ext-card" style={{ padding: 0, gap: 0 }}>
      <button
        onClick={() => setOpen((v) => !v)}
        style={{
          display: 'flex',
          alignItems: 'center',
          gap: 8,
          width: '100%',
          padding: '12px 14px',
          background: 'transparent',
          border: 'none',
          cursor: 'pointer',
          color: 'var(--text-primary)',
          fontWeight: 600,
          fontSize: 13,
          textAlign: 'left',
        }}
      >
        <span style={{ transform: open ? 'rotate(90deg)' : 'none', transition: 'transform 120ms ease' }}>▸</span>
        <span>Quick Import</span>
        <span className="zf-ext-tag" style={{ marginLeft: 'auto', fontWeight: 400 }}>
          Paste JSON / npx / uvx
        </span>
      </button>
      {open && (
        <div style={{ padding: '0 14px 14px', display: 'flex', flexDirection: 'column', gap: 10 }}>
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
            <button className="zf-btn primary" disabled={!raw.trim() || importing} onClick={() => void runImport()}>
              {importing ? 'Importing…' : 'Import'}
            </button>
            {raw && (
              <button className="zf-btn" disabled={importing} onClick={() => { setRaw(''); setFeedback(null); }}>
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
    <div className="zf-ext-card">
      <div className="zf-ext-name">
        <span>{item.title || item.name}</span>
        <span className="zf-ext-tag" style={{ marginLeft: 'auto', color: 'var(--accent)', background: 'var(--accent-soft)', whiteSpace: 'nowrap' }}>
          {item.registry_type}
        </span>
        {item.version && <span className="zf-ext-tag" style={{ whiteSpace: 'nowrap' }}>v{item.version}</span>}
      </div>
      {item.title && item.title !== item.name && (
        <div style={{ fontSize: 11, color: 'var(--text-muted)', fontFamily: '"SF Mono", ui-monospace, monospace', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
          {item.name}
        </div>
      )}
      {item.description && <div className="zf-ext-desc">{item.description}</div>}
      {item.repository_url && (
        <a href={item.repository_url} target="_blank" rel="noreferrer noopener" style={{ fontSize: 11.5, color: 'var(--accent)', textDecoration: 'none' }}>
          {repoHost(item.repository_url)} ↗
        </a>
      )}
      {item.required_env.length > 0 && (
        <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>Needs env: {item.required_env.join(', ')}</div>
      )}
      {expanded && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 6, padding: 8, borderRadius: 8, background: 'var(--surface-active)' }}>
          {item.required_env.map((name) => (
            <input
              key={name}
              type="password"
              autoComplete="off"
              value={envDrafts[`${key}:${name}`] ?? ''}
              onChange={(e) => onEnvChange(name, e.target.value)}
              placeholder={`${name} (required)`}
              style={{ padding: '6px 9px', borderRadius: 7, border: '1px solid var(--border-color)', background: 'var(--surface-bg)', fontFamily: '"SF Mono", ui-monospace, monospace', fontSize: 12, outline: 'none' }}
            />
          ))}
        </div>
      )}
      <div className="zf-ext-actions" style={{ alignItems: 'center' }}>
        {installed ? (
          <span className="zf-ext-tag" style={{ color: 'var(--accent)', background: 'var(--accent-soft)', whiteSpace: 'nowrap' }}>✓ Installed</span>
        ) : !canInstall(item) ? (
          <span className="zf-ext-tag" style={{ whiteSpace: 'nowrap' }}>Remote only</span>
        ) : expanded ? (
          <>
            <button className="zf-btn primary" disabled={installing || missingEnv} onClick={onInstall}>
              {installing ? 'Installing…' : 'Confirm Install'}
            </button>
            <button className="zf-btn" disabled={installing} onClick={onToggleEnv}>Cancel</button>
          </>
        ) : (
          <button className="zf-btn primary" disabled={installing} onClick={onToggleEnv}>
            {installing ? 'Installing…' : '+ Install'}
          </button>
        )}
      </div>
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
    <div style={{ display: 'flex', flexDirection: 'column', gap: 14, marginBottom: 24 }}>
      <div>
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', marginBottom: 10, gap: 10, flexWrap: 'wrap' }}>
          <h2 style={{ fontSize: 14, fontWeight: 600, margin: 0 }}>Official MCP Registry</h2>
          <form onSubmit={(e) => { e.preventDefault(); void search(query); }} style={{ display: 'flex', gap: 6, flex: '1 1 260px', maxWidth: 460 }}>
            <input
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="Search 1,000+ community servers…"
              style={{ flex: 1, minWidth: 0, padding: '7px 11px', borderRadius: 8, border: '1px solid var(--border-color)', background: 'var(--surface-bg)', outline: 'none' }}
            />
            <button className="zf-btn primary" type="submit" disabled={loading}>
              {loading ? '…' : 'Search'}
            </button>
            {!showHint && (
              <button className="zf-btn" type="button" onClick={clearResults}>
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
            <div style={{ minWidth: 0, flex: '1 1 280px' }}>
              <div style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>
                Search 1,000+ servers in the official MCP Registry, or pick a
                curated server above.
              </div>
              <div style={{ fontSize: 11.5, color: 'var(--text-muted)', marginTop: 2 }}>
                Try “github”, “postgres”, “browser”, “slack”… or browse what&apos;s newest.
              </div>
            </div>
            <button
              className="zf-btn"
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
              <div style={{ fontSize: 11.5, color: 'var(--text-muted)', marginBottom: 8 }}>
                Latest additions to the registry
              </div>
            )}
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
              {!loading && items.length === 0 && !offline && (
                <p style={{ color: 'var(--text-muted)', gridColumn: '1 / -1' }}>
                  {submitted ? `No registry servers match “${submitted}”.` : 'No servers returned by the public MCP registry.'}
                </p>
              )}
            </div>
          </>
        )}
      </div>
      <QuickImportCard onImported={onImported} />
    </div>
  );
}

export default McpRegistryPanel;
