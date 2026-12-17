import { useEffect, useMemo, useState } from 'react';
import {
  api,
  type McpPreset,
  type McpServerInfo,
  type SkillCatalogItem,
  type SkillInfo,
} from '../api';
import { McpRegistryPanel } from './McpRegistryPanel';

type SubTab = 'discover' | 'skills' | 'mcp';

const CATEGORY_ICONS: Record<string, string> = {
  coding: '⌘',
  research: '◎',
  productivity: '✓',
  data: '▤',
  web: '◍',
  automation: '⚙',
  official: '✦',
  database: '▤',
  design: '◈',
  devtools: '⌘',
  communication: '✉',
  search: '◍',
  files: '▤',
  ai: '✦',
};

function iconFor(category: string): string {
  return CATEGORY_ICONS[category.toLowerCase()] ?? '✦';
}

export function ExtensionsView() {
  const [tab, setTab] = useState<SubTab>('discover');
  const [category, setCategory] = useState('All');
  const [query, setQuery] = useState('');
  const [skills, setSkills] = useState<SkillInfo[]>([]);
  const [catalog, setCatalog] = useState<SkillCatalogItem[]>([]);
  const [servers, setServers] = useState<McpServerInfo[]>([]);
  const [presets, setPresets] = useState<McpPreset[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);

  const [customSkillName, setCustomSkillName] = useState('');
  const [customSkillDesc, setCustomSkillDesc] = useState('');
  const [customSkillContent, setCustomSkillContent] = useState('');
  const [showSkillForm, setShowSkillForm] = useState(false);
  const [customMcpName, setCustomMcpName] = useState('');
  const [customMcpCommand, setCustomMcpCommand] = useState('');
  const [customMcpArgs, setCustomMcpArgs] = useState('');
  const [showMcpForm, setShowMcpForm] = useState(false);

  const load = async () => {
    setLoading(true);
    setError(null);
    try {
      const [skillRes, mcpRes] = await Promise.all([
        api.skills(),
        api.mcpServers(),
      ]);
      setSkills(skillRes.skills ?? []);
      setCatalog(skillRes.catalog ?? []);
      setServers(mcpRes.servers ?? []);
      setPresets(mcpRes.presets ?? []);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  const installedSkillNames = useMemo(
    () => new Set(skills.map((s) => s.name.toLowerCase())),
    [skills]
  );

  const installedServerNames = useMemo(
    () => new Set(servers.map((s) => s.name.toLowerCase())),
    [servers]
  );

  const categories = useMemo(() => {
    const set = new Set<string>(['All']);
    for (const item of catalog) set.add(item.category);
    for (const item of presets) set.add(item.category);
    return Array.from(set).sort((a, b) =>
      a === 'All' ? -1 : b === 'All' ? 1 : a.localeCompare(b)
    );
  }, [catalog, presets]);

  const q = query.trim().toLowerCase();
  const activeCategory = category || 'All';

  const filteredCatalog = useMemo(
    () =>
      catalog.filter((item) => {
        const matchesCategory =
          activeCategory === 'All' || item.category === activeCategory;
        const matchesQuery =
          !q ||
          [item.name, item.description, item.category, item.content].some((v) =>
            v.toLowerCase().includes(q)
          );
        return matchesCategory && matchesQuery;
      }),
    [catalog, activeCategory, q]
  );

  const filteredPresets = useMemo(
    () =>
      presets.filter((item) => {
        const matchesCategory =
          activeCategory === 'All' || item.category === activeCategory;
        const matchesQuery =
          !q ||
          [item.name, item.description, item.category, item.command, ...item.args].some(
            (v) => v.toLowerCase().includes(q)
          );
        return matchesCategory && matchesQuery;
      }),
    [presets, activeCategory, q]
  );

  const filteredSkills = useMemo(
    () =>
      skills.filter((item) => {
        const matchesQuery =
          !q ||
          [item.name, item.description, item.source].some((v) =>
            v.toLowerCase().includes(q)
          );
        return matchesQuery;
      }),
    [skills, q]
  );

  const filteredServers = useMemo(
    () =>
      servers.filter((item) => {
        const matchesQuery =
          !q ||
          [item.name, item.command, ...item.args].some((v) =>
            v.toLowerCase().includes(q)
          );
        return matchesQuery;
      }),
    [servers, q]
  );

  const installSkill = async (item: SkillCatalogItem) => {
    setBusy(`skill:${item.id}`);
    setError(null);
    try {
      await api.installSkill({
        name: item.name,
        content: item.content,
        description: item.description,
      });
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const removeSkill = async (name: string) => {
    setBusy(`skill-remove:${name}`);
    setError(null);
    try {
      await api.installSkill({
        name,
        content: 'disabled: true',
        description: 'Disabled via ZenForge Desktop',
      });
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const installPreset = async (preset: McpPreset) => {
    setBusy(`mcp:${preset.name}`);
    setError(null);
    try {
      await api.addMcpServer({
        name: preset.name,
        command: preset.command,
        args: preset.args,
      });
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const createCustomSkill = async () => {
    if (!customSkillName.trim()) return;
    setBusy('custom-skill');
    setError(null);
    try {
      await api.installSkill({
        name: customSkillName.trim(),
        content:
          customSkillContent.trim() ||
          `# ${customSkillName.trim()}\n\n${customSkillDesc.trim()}`,
        description: customSkillDesc.trim(),
      });
      setCustomSkillName('');
      setCustomSkillDesc('');
      setCustomSkillContent('');
      setShowSkillForm(false);
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const createCustomMcp = async () => {
    if (!customMcpName.trim() || !customMcpCommand.trim()) return;
    setBusy('custom-mcp');
    setError(null);
    try {
      await api.addMcpServer({
        name: customMcpName.trim(),
        command: customMcpCommand.trim(),
        args: customMcpArgs
          .split(/\s+/)
          .map((a) => a.trim())
          .filter(Boolean),
      });
      setCustomMcpName('');
      setCustomMcpCommand('');
      setCustomMcpArgs('');
      setShowMcpForm(false);
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="zf-page">
      <div className="zf-page-inner">
        <h1 className="zf-page-title">Extensions Discover Hub</h1>
        <p className="zf-page-sub">
          One-click curated skills and official MCP connectors to expand your
          agent&apos;s capabilities.
        </p>

        <div
          style={{
            display: 'flex',
            alignItems: 'center',
            gap: 12,
            flexWrap: 'wrap',
            marginBottom: 14,
          }}
        >
          <div style={{ display: 'flex', gap: 4, flexWrap: 'wrap' }}>
            <button
              className={`zf-btn ${tab === 'discover' ? 'primary' : ''}`}
              onClick={() => setTab('discover')}
            >
              Discover
            </button>
            <button
              className={`zf-btn ${tab === 'skills' ? 'primary' : ''}`}
              onClick={() => setTab('skills')}
            >
              Skills ({skills.length})
            </button>
            <button
              className={`zf-btn ${tab === 'mcp' ? 'primary' : ''}`}
              onClick={() => setTab('mcp')}
            >
              MCP Connectors ({servers.length})
            </button>
          </div>

          <input
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search skills, connectors, categories…"
            style={{
              flex: '1 1 220px',
              minWidth: 200,
              padding: '7px 11px',
              borderRadius: 8,
              border: '1px solid var(--border-color)',
              background: 'var(--surface-bg)',
              outline: 'none',
            }}
          />
        </div>

        <div
          style={{
            display: 'flex',
            gap: 6,
            flexWrap: 'wrap',
            marginBottom: 16,
          }}
        >
          {categories.map((cat) => (
            <button
              key={cat}
              onClick={() => setCategory(cat)}
              className="zf-ext-tag"
              style={{
                cursor: 'pointer',
                border:
                  activeCategory === cat
                    ? '1px solid var(--accent)'
                    : '1px solid transparent',
                background:
                  activeCategory === cat
                    ? 'var(--accent-soft)'
                    : 'var(--surface-active)',
                color:
                  activeCategory === cat
                    ? 'var(--accent)'
                    : 'var(--text-secondary)',
                padding: '4px 11px',
              }}
            >
              {cat}
            </button>
          ))}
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

        {loading ? (
          <p style={{ color: 'var(--text-secondary)' }}>Loading extensions…</p>
        ) : tab === 'discover' ? (
          <>
            <div
              style={{
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                marginBottom: 10,
              }}
            >
              <h2 style={{ fontSize: 14, fontWeight: 600, margin: 0 }}>
                Curated Skills
              </h2>
              <button
                className="zf-btn"
                onClick={() => {
                  setShowSkillForm((v) => !v);
                  setShowMcpForm(false);
                }}
              >
                + Create Custom Skill
              </button>
            </div>

            {showSkillForm && (
              <div
                className="zf-ext-card"
                style={{ marginBottom: 12 }}
              >
                <div className="zf-field">
                  <label>Skill Name</label>
                  <input
                    value={customSkillName}
                    onChange={(e) => setCustomSkillName(e.target.value)}
                    placeholder="e.g. release-notes"
                  />
                </div>
                <div className="zf-field">
                  <label>Description</label>
                  <input
                    value={customSkillDesc}
                    onChange={(e) => setCustomSkillDesc(e.target.value)}
                    placeholder="What does this skill do?"
                  />
                </div>
                <div className="zf-field">
                  <label>Content</label>
                  <textarea
                    rows={3}
                    value={customSkillContent}
                    onChange={(e) => setCustomSkillContent(e.target.value)}
                    placeholder="Skill instructions / markdown…"
                  />
                </div>
                <div className="zf-ext-actions">
                  <button
                    className="zf-btn primary"
                    disabled={!customSkillName.trim() || busy === 'custom-skill'}
                    onClick={createCustomSkill}
                  >
                    {busy === 'custom-skill' ? 'Saving…' : 'Save Skill'}
                  </button>
                  <button
                    className="zf-btn"
                    onClick={() => setShowSkillForm(false)}
                  >
                    Cancel
                  </button>
                </div>
              </div>
            )}

            <div className="zf-grid-2" style={{ marginBottom: 22 }}>
              {filteredCatalog.map((item) => {
                const installed = installedSkillNames.has(item.name.toLowerCase());
                const isBusy = busy === `skill:${item.id}` || busy === `skill-remove:${item.name}`;
                return (
                  <div className="zf-ext-card" key={item.id}>
                    <div className="zf-ext-name">
                      <span
                        style={{
                          width: 26,
                          height: 26,
                          flex: '0 0 26px',
                          borderRadius: 8,
                          display: 'grid',
                          placeItems: 'center',
                          background: 'var(--accent-soft)',
                          color: 'var(--accent)',
                          fontSize: 13,
                        }}
                      >
                        {iconFor(item.category)}
                      </span>
                      <span>{item.name}</span>
                      <span className="zf-ext-tag" style={{ marginLeft: 'auto' }}>
                        {item.category}
                      </span>
                    </div>
                    <div className="zf-ext-desc">{item.description}</div>
                    <div className="zf-ext-actions">
                      {installed ? (
                        <>
                          <span
                            className="zf-ext-tag"
                            style={{
                              color: 'var(--accent)',
                              background: 'var(--accent-soft)',
                              whiteSpace: 'nowrap',
                            }}
                          >
                            ✓ Installed
                          </span>
                          <button
                            className="zf-btn"
                            disabled={isBusy}
                            onClick={() => removeSkill(item.name)}
                          >
                            {isBusy ? 'Working…' : 'Remove'}
                          </button>
                        </>
                      ) : (
                        <button
                          className="zf-btn primary"
                          disabled={isBusy}
                          onClick={() => installSkill(item)}
                        >
                          {isBusy ? 'Installing…' : '+ Install'}
                        </button>
                      )}
                    </div>
                  </div>
                );
              })}
              {filteredCatalog.length === 0 && (
                <p style={{ color: 'var(--text-muted)', gridColumn: '1 / -1' }}>
                  No skills match this filter.
                </p>
              )}
            </div>

            <div
              style={{
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                marginBottom: 10,
              }}
            >
              <h2 style={{ fontSize: 14, fontWeight: 600, margin: 0 }}>
                Official MCP Connectors
              </h2>
              <button
                className="zf-btn"
                onClick={() => {
                  setShowMcpForm((v) => !v);
                  setShowSkillForm(false);
                }}
              >
                + Add Custom MCP
              </button>
            </div>

            {showMcpForm && (
              <div className="zf-ext-card" style={{ marginBottom: 12 }}>
                <div className="zf-field">
                  <label>Server Name</label>
                  <input
                    value={customMcpName}
                    onChange={(e) => setCustomMcpName(e.target.value)}
                    placeholder="e.g. filesystem"
                  />
                </div>
                <div className="zf-field">
                  <label>Command</label>
                  <input
                    value={customMcpCommand}
                    onChange={(e) => setCustomMcpCommand(e.target.value)}
                    placeholder="e.g. npx"
                  />
                </div>
                <div className="zf-field">
                  <label>Arguments (space separated)</label>
                  <input
                    value={customMcpArgs}
                    onChange={(e) => setCustomMcpArgs(e.target.value)}
                    placeholder="-y @modelcontextprotocol/server-filesystem"
                  />
                </div>
                <div className="zf-ext-actions">
                  <button
                    className="zf-btn primary"
                    disabled={
                      !customMcpName.trim() ||
                      !customMcpCommand.trim() ||
                      busy === 'custom-mcp'
                    }
                    onClick={createCustomMcp}
                  >
                    {busy === 'custom-mcp' ? 'Saving…' : 'Save MCP'}
                  </button>
                  <button
                    className="zf-btn"
                    onClick={() => setShowMcpForm(false)}
                  >
                    Cancel
                  </button>
                </div>
              </div>
            )}

            <div className="zf-grid-2">
              {filteredPresets.map((preset) => {
                const installed = installedServerNames.has(preset.name.toLowerCase());
                const isBusy = busy === `mcp:${preset.name}`;
                return (
                  <div className="zf-ext-card" key={preset.name}>
                    <div className="zf-ext-name">
                      <span
                        style={{
                          width: 26,
                          height: 26,
                          flex: '0 0 26px',
                          borderRadius: 8,
                          display: 'grid',
                          placeItems: 'center',
                          background: 'var(--accent-soft)',
                          color: 'var(--accent)',
                          fontSize: 13,
                        }}
                      >
                        {iconFor(preset.category)}
                      </span>
                      <span>{preset.name}</span>
                      <span className="zf-ext-tag" style={{ marginLeft: 'auto' }}>
                        {preset.category}
                      </span>
                    </div>
                    <div className="zf-ext-desc">{preset.description}</div>
                    <div
                      style={{
                        fontSize: 11,
                        color: 'var(--text-muted)',
                        fontFamily: '"SF Mono", ui-monospace, monospace',
                        overflow: 'hidden',
                        textOverflow: 'ellipsis',
                        whiteSpace: 'nowrap',
                      }}
                    >
                      {[preset.command, ...preset.args].join(' ')}
                    </div>
                    <div className="zf-ext-actions">
                      {installed ? (
                        <span
                          className="zf-ext-tag"
                          style={{
                            color: 'var(--accent)',
                            background: 'var(--accent-soft)',
                            whiteSpace: 'nowrap',
                          }}
                        >
                          ✓ Installed
                        </span>
                      ) : (
                        <button
                          className="zf-btn primary"
                          disabled={isBusy}
                          onClick={() => installPreset(preset)}
                        >
                          {isBusy ? 'Installing…' : '+ Install'}
                        </button>
                      )}
                    </div>
                  </div>
                );
              })}
              {filteredPresets.length === 0 && (
                <p style={{ color: 'var(--text-muted)', gridColumn: '1 / -1' }}>
                  No connectors match this filter.
                </p>
              )}
            </div>
          </>
        ) : tab === 'skills' ? (
          <>
            <div className="zf-grid-2">
              {filteredSkills.map((skill) => (
                <div className="zf-ext-card" key={skill.path || skill.name}>
                  <div className="zf-ext-name">
                    <span>{skill.name}</span>
                    <span className="zf-ext-tag" style={{ marginLeft: 'auto' }}>
                      {skill.source}
                    </span>
                  </div>
                  <div className="zf-ext-desc">{skill.description}</div>
                  <div className="zf-ext-actions">
                    <span
                      className="zf-ext-tag"
                      style={{
                        color: 'var(--accent)',
                        background: 'var(--accent-soft)',
                        whiteSpace: 'nowrap',
                      }}
                    >
                      ✓ Installed
                    </span>
                    <button
                      className="zf-btn"
                      disabled={busy === `skill-remove:${skill.name}`}
                      onClick={() => removeSkill(skill.name)}
                    >
                      {busy === `skill-remove:${skill.name}` ? 'Working…' : 'Remove'}
                    </button>
                  </div>
                </div>
              ))}
              {filteredSkills.length === 0 && (
                <p style={{ color: 'var(--text-muted)', gridColumn: '1 / -1' }}>
                  No installed skills yet. Browse the Discover tab to add one.
                </p>
              )}
            </div>
          </>
        ) : (
          <>
            <McpRegistryPanel onImported={load} installedNames={installedServerNames} />
            <div className="zf-grid-2">
            {filteredServers.map((server) => (
              <div className="zf-ext-card" key={server.id}>
                <div className="zf-ext-name">
                  <span>{server.name}</span>
                  <span className="zf-ext-tag" style={{ marginLeft: 'auto' }}>
                    {server.enabled ? 'Enabled' : 'Disabled'}
                  </span>
                </div>
                <div
                  style={{
                    fontSize: 11.5,
                    color: 'var(--text-muted)',
                    fontFamily: '"SF Mono", ui-monospace, monospace',
                    overflow: 'hidden',
                    textOverflow: 'ellipsis',
                    whiteSpace: 'nowrap',
                  }}
                >
                  {[server.command, ...server.args].join(' ')}
                </div>
              </div>
            ))}
            {filteredServers.length === 0 && (
              <p style={{ color: 'var(--text-muted)', gridColumn: '1 / -1' }}>
                No MCP connectors installed yet.
              </p>
            )}
            </div>
          </>
        )}
      </div>
    </div>
  );
}

export default ExtensionsView;
