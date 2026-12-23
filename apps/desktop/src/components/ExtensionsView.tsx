import { useEffect, useMemo, useState } from 'react';
import { Plus, Search } from 'lucide-react';
import {
  api,
  isZeroConfigPreset,
  presetEnvRequirements,
  type McpPreset,
  type McpServerInfo,
  type SkillCandidate,
  type SkillCatalogItem,
  type SkillInfo,
} from '../api';
import {
  FEATURED_CATEGORY,
  filterPresets,
  homepageHost,
  presetCategories,
  sortRecommendedPresets,
} from '../mcpPresets';
import { McpRegistryPanel } from './McpRegistryPanel';

type SubTab = 'skills' | 'mcp';

const CATEGORY_ICONS: Record<string, string> = {
  coding: '⌘',
  research: '◎',
  productivity: '✓',
  data: '▤',
  'data & cloud': '▤',
  'docs & search': '◍',
  browser: '◍',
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

function PresetCard({
  preset,
  installed,
  installing,
  expanded,
  envDrafts,
  onEnvChange,
  onToggle,
  onInstall,
}: {
  preset: McpPreset;
  installed: boolean;
  installing: boolean;
  expanded: boolean;
  envDrafts: Record<string, string>;
  onEnvChange: (name: string, value: string) => void;
  onToggle: () => void;
  onInstall: () => void;
}) {
  const envVars = presetEnvRequirements(preset);
  const needsKey = envVars.length > 0;
  const missingEnv = envVars.some(
    (name) => !(envDrafts[`${preset.name}:${name}`] ?? '').trim()
  );
  const host = homepageHost(preset.homepage);
  return (
    <div className={`zf-ext-card${expanded ? ' is-open' : ''}`}>
      <div className="zf-ext-name">
        <span className="zf-ext-icon">{iconFor(preset.category)}</span>
        <span className="zf-ext-title">{preset.name}</span>
        {preset.featured && (
          <span className="zf-ext-star" title="Featured" aria-label="Featured">
            ★
          </span>
        )}
        <span className="zf-ext-tag" style={{ marginLeft: 'auto' }}>
          {preset.category}
        </span>
        {installed ? (
          <span className="zf-ext-tag accent">Installed</span>
        ) : needsKey ? (
          <button
            className="zf-ext-btn"
            disabled={installing}
            onClick={onToggle}
          >
            {installing ? 'Installing…' : expanded ? 'Cancel' : 'Set Key…'}
          </button>
        ) : (
          <button
            className="zf-ext-btn primary"
            disabled={installing}
            onClick={onInstall}
          >
            {installing ? 'Installing…' : 'Install'}
          </button>
        )}
      </div>
      <div className="zf-ext-desc">{preset.description}</div>
      <div className="zf-ext-meta">
        {needsKey ? (
          <span>API Key</span>
        ) : (
          <span style={{ color: 'var(--diff-add-text)' }}>Zero-config</span>
        )}
        {host && (
          <a
            className="zf-ext-host"
            href={preset.homepage}
            target="_blank"
            rel="noreferrer noopener"
            onClick={(e) => e.stopPropagation()}
          >
            {host} ↗
          </a>
        )}
      </div>
      {expanded && needsKey && !installed && (
        <div className="zf-ext-drawer">
          <div className="zf-ext-drawer-note">
            Enter your {envVars.length > 1 ? 'keys' : 'key'} to run this server.
            Stored locally on this device.
          </div>
          {envVars.map((name) => (
            <label key={name}>
              <span>{name}</span>
              <input
                type="password"
                autoComplete="off"
                spellCheck={false}
                autoFocus
                value={envDrafts[`${preset.name}:${name}`] ?? ''}
                onChange={(e) => onEnvChange(name, e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !installing && !missingEnv) {
                    e.preventDefault();
                    onInstall();
                  }
                  if (e.key === 'Escape' && !installing) {
                    e.preventDefault();
                    onToggle();
                  }
                }}
                placeholder={`Paste ${name}`}
              />
            </label>
          ))}
          <div className="zf-ext-drawer-actions">
            <button
              className="zf-ext-btn primary"
              style={{ marginLeft: 0 }}
              disabled={installing || missingEnv}
              onClick={onInstall}
            >
              {installing ? 'Installing…' : 'Save & Install'}
            </button>
            <button
              className="zf-ext-btn"
              style={{ marginLeft: 0 }}
              disabled={installing}
              onClick={onToggle}
            >
              Cancel
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

function CategoryPills({
  categories,
  active,
  onChange,
}: {
  categories: string[];
  active: string;
  onChange: (cat: string) => void;
}) {
  return (
    <div className="zf-ext-pills">
      {categories.map((cat) => (
        <button
          key={cat}
          onClick={() => onChange(cat)}
          className={`zf-ext-pill${active === cat ? ' active' : ''}`}
        >
          {cat === FEATURED_CATEGORY ? `★ ${cat}` : cat}
        </button>
      ))}
    </div>
  );
}

export function ExtensionsView() {
  const [tab, setTab] = useState<SubTab>('skills');
  const [category, setCategory] = useState('All');
  const [query, setQuery] = useState('');
  const [skills, setSkills] = useState<SkillInfo[]>([]);
  const [catalog, setCatalog] = useState<SkillCatalogItem[]>([]);
  const [candidates, setCandidates] = useState<SkillCandidate[]>([]);
  const [servers, setServers] = useState<McpServerInfo[]>([]);
  const [presets, setPresets] = useState<McpPreset[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);

  const [showSkillForm, setShowSkillForm] = useState(false);
  const [customSkillName, setCustomSkillName] = useState('');
  const [customSkillDesc, setCustomSkillDesc] = useState('');
  const [customSkillContent, setCustomSkillContent] = useState('');
  const [showMcpForm, setShowMcpForm] = useState(false);
  const [customMcpName, setCustomMcpName] = useState('');
  const [customMcpCommand, setCustomMcpCommand] = useState('');
  const [customMcpArgs, setCustomMcpArgs] = useState('');

  const [presetCategory, setPresetCategory] = useState('All');
  const [expandedPreset, setExpandedPreset] = useState<string | null>(null);
  const [presetEnvDrafts, setPresetEnvDrafts] = useState<Record<string, string>>({});
  const [notice, setNotice] = useState<string | null>(null);

  const load = async (silent = false) => {
    if (!silent) setLoading(true);
    setError(null);
    try {
      const [skillRes, mcpRes, candidateRes] = await Promise.all([
        api.skills(),
        api.mcpServers(),
        api.skillCandidates().catch(() => ({ candidates: [] })),
      ]);
      setSkills(skillRes.skills ?? []);
      setCatalog(skillRes.catalog ?? []);
      setCandidates(candidateRes.candidates ?? []);
      setServers(mcpRes.servers ?? []);
      setPresets(mcpRes.presets ?? []);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (!silent) setLoading(false);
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
    return Array.from(set).sort((a, b) =>
      a === 'All' ? -1 : b === 'All' ? 1 : a.localeCompare(b)
    );
  }, [catalog]);

  const q = query.trim().toLowerCase();
  const activeCategory = category || 'All';

  const presetCats = useMemo(() => presetCategories(presets), [presets]);

  const activePresetCategory =
    presetCategory !== 'All' && !presetCats.includes(presetCategory)
      ? 'All'
      : presetCategory;

  const recommendedPresets = useMemo(
    () => sortRecommendedPresets(presets),
    [presets]
  );

  const filteredPresets = useMemo(
    () => filterPresets(recommendedPresets, activePresetCategory, query),
    [recommendedPresets, activePresetCategory, query]
  );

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
      await load(true);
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
      await load(true);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const promoteCandidate = async (candidate: SkillCandidate) => {
    setBusy(`candidate:${candidate.slug}`);
    setError(null);
    setNotice(null);
    try {
      await api.promoteSkillCandidate(candidate.slug);
      setNotice(`Promoted ${candidate.name}`);
      await load(true);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const removeMcpServer = async (server: McpServerInfo) => {
    setBusy(`mcp-remove:${server.id}`);
    setError(null);
    try {
      await api.deleteMcpServer(server.id);
      setNotice(`Removed ${server.name}`);
      await load(true);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const installPreset = async (preset: McpPreset) => {
    setBusy(`mcp:${preset.name}`);
    setError(null);
    const env: Record<string, string> = {};
    for (const name of presetEnvRequirements(preset)) {
      const value = (presetEnvDrafts[`${preset.name}:${name}`] ?? '').trim();
      if (value) env[name] = value;
    }
    setNotice(null);
    try {
      await api.addMcpServer({
        name: preset.name,
        command: preset.command,
        args: preset.args ?? [],
        ...(Object.keys(env).length > 0 ? { env } : {}),
      });
      setExpandedPreset((cur) => (cur === preset.name ? null : cur));
      setPresetEnvDrafts((prev) => {
        const next = { ...prev };
        for (const key of Object.keys(next)) {
          if (key.startsWith(`${preset.name}:`)) delete next[key];
        }
        return next;
      });
      setNotice(`Installed ${preset.name}`);
      await load(true);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const togglePresetDrawer = (preset: McpPreset) => {
    if (isZeroConfigPreset(preset)) {
      void installPreset(preset);
      return;
    }
    setExpandedPreset((cur) => (cur === preset.name ? null : preset.name));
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
      await load(true);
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
      await load(true);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="zf-page">
      <div className="zf-page-inner">
        <h1 className="zf-page-title">Extensions</h1>
        <p className="zf-page-sub">
          Curated skills and MCP servers — install in one click, or browse the
          live official MCP Registry.
        </p>

        <div className="zf-ext-toolbar">
          <div className="zf-ext-seg" role="tablist" aria-label="Extensions">
            <button
              role="tab"
              aria-selected={tab === 'skills'}
              className={tab === 'skills' ? 'active' : ''}
              onClick={() => setTab('skills')}
            >
              Skills
              <span className="zf-ext-seg-count">{skills.length}</span>
            </button>
            <button
              role="tab"
              aria-selected={tab === 'mcp'}
              className={tab === 'mcp' ? 'active' : ''}
              onClick={() => setTab('mcp')}
            >
              MCP
              <span className="zf-ext-seg-count">{servers.length}</span>
            </button>
          </div>

          <div className="zf-ext-search">
            <Search size={14} strokeWidth={2} />
            <input
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder={
                tab === 'skills' ? 'Search skills…' : 'Search MCP servers…'
              }
              aria-label={
                tab === 'skills' ? 'Search skills' : 'Search MCP servers'
              }
            />
          </div>

          {tab === 'skills' ? (
            <button
              className="zf-ext-btn primary zf-ext-new"
              onClick={() => setShowSkillForm((v) => !v)}
            >
              <Plus size={13} strokeWidth={2.4} />
              {showSkillForm ? 'Close' : 'New Skill'}
            </button>
          ) : (
            <button
              className="zf-ext-btn primary zf-ext-new"
              onClick={() => setShowMcpForm((v) => !v)}
            >
              <Plus size={13} strokeWidth={2.4} />
              {showMcpForm ? 'Close' : 'Custom MCP'}
            </button>
          )}
        </div>

        {error && (
          <div className="zf-ext-notice error" role="alert">
            <span style={{ flex: 1 }}>{error}</span>
            <button
              className="zf-ext-linkbtn"
              onClick={() => setError(null)}
              aria-label="Dismiss error"
            >
              ×
            </button>
          </div>
        )}

        {notice && (
          <div className="zf-ext-notice">
            <span style={{ flex: 1 }}>✓ {notice}</span>
            <button
              className="zf-ext-linkbtn"
              onClick={() => setNotice(null)}
              aria-label="Dismiss notice"
            >
              ×
            </button>
          </div>
        )}

        {loading ? (
          <p style={{ color: 'var(--text-secondary)' }}>Loading extensions…</p>
        ) : tab === 'skills' ? (
          <>
            {skills.length > 0 && (
              <section className="zf-ext-section">
                <div className="zf-ext-section-head">
                  <h2 className="zf-ext-section-title">Installed</h2>
                  <span className="zf-ext-section-count">{skills.length}</span>
                </div>
                <div className="zf-ext-rows">
                  {filteredSkills.map((skill) => {
                    const isBusy = busy === `skill-remove:${skill.name}`;
                    const isWorkspace =
                      skill.source.toLowerCase() === 'workspace';
                    return (
                      <div
                        className="zf-ext-row"
                        key={skill.path || skill.name}
                      >
                        <div className="zf-ext-row-main">
                          <span className="zf-ext-row-name">{skill.name}</span>
                          <span className="zf-ext-row-sub">
                            {skill.description}
                          </span>
                        </div>
                        <div className="zf-ext-row-actions">
                          {isWorkspace && (
                            <span className="zf-ext-tag">Workspace</span>
                          )}
                          <button
                            className="zf-ext-linkbtn"
                            disabled={isBusy}
                            onClick={() => removeSkill(skill.name)}
                          >
                            {isBusy ? 'Removing…' : 'Remove'}
                          </button>
                        </div>
                      </div>
                    );
                  })}
                  {filteredSkills.length === 0 && (
                    <p
                      className="zf-ext-empty"
                      style={{ padding: 12, textAlign: 'left' }}
                    >
                      No installed skills match “{query.trim()}”.
                    </p>
                  )}
                </div>
              </section>
            )}

            {candidates.length > 0 && (
              <section className="zf-ext-section">
                <div className="zf-ext-section-head">
                  <h2 className="zf-ext-section-title">
                    Auto-Distilled Candidates ({candidates.length})
                  </h2>
                </div>
                <div className="zf-ext-rows">
                  {candidates.map((candidate) => {
                    const isPromoting = busy === `candidate:${candidate.slug}`;
                    return (
                      <div className="zf-ext-row" key={candidate.slug}>
                        <div className="zf-ext-row-main">
                          <span className="zf-ext-row-name">{candidate.name}</span>
                          <span className="zf-ext-row-sub">{candidate.description}</span>
                        </div>
                        <div className="zf-ext-row-actions">
                          <button
                            className="zf-ext-btn primary"
                            disabled={isPromoting}
                            onClick={() => promoteCandidate(candidate)}
                          >
                            {isPromoting ? 'Promoting…' : 'Promote'}
                          </button>
                        </div>
                      </div>
                    );
                  })}
                </div>
              </section>
            )}

            {showSkillForm && (
              <div className="zf-ext-form">
                <div className="zf-ext-form-row">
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
                    className="zf-ext-btn primary"
                    style={{ marginLeft: 0 }}
                    disabled={
                      !customSkillName.trim() || busy === 'custom-skill'
                    }
                    onClick={createCustomSkill}
                  >
                    {busy === 'custom-skill' ? 'Saving…' : 'Save Skill'}
                  </button>
                  <button
                    className="zf-ext-btn"
                    style={{ marginLeft: 0 }}
                    onClick={() => setShowSkillForm(false)}
                  >
                    Cancel
                  </button>
                </div>
              </div>
            )}

            <section className="zf-ext-section">
              <div className="zf-ext-section-head">
                <h2 className="zf-ext-section-title">Browse Skills</h2>
                <span className="zf-ext-section-count">
                  {filteredCatalog.length}/{catalog.length}
                </span>
              </div>
              <CategoryPills
                categories={categories}
                active={activeCategory}
                onChange={setCategory}
              />
              <div className="zf-grid-2">
                {filteredCatalog.map((item) => {
                  const installed = installedSkillNames.has(
                    item.name.toLowerCase()
                  );
                  const isBusy = busy === `skill:${item.id}`;
                  return (
                    <div className="zf-ext-card" key={item.id}>
                      <div className="zf-ext-name">
                        <span className="zf-ext-icon">
                          {iconFor(item.category)}
                        </span>
                        <span className="zf-ext-title">{item.name}</span>
                        {item.featured && (
                          <span
                            className="zf-ext-star"
                            title="Featured"
                            aria-label="Featured"
                          >
                            ★
                          </span>
                        )}
                        <span
                          className="zf-ext-tag"
                          style={{ marginLeft: 'auto' }}
                        >
                          {item.category}
                        </span>
                      </div>
                      <div className="zf-ext-desc">{item.description}</div>
                      <div className="zf-ext-actions">
                        {installed ? (
                          <button
                            className="zf-ext-btn danger"
                            disabled={isBusy}
                            onClick={() => removeSkill(item.name)}
                          >
                            {isBusy ? 'Removing…' : 'Remove'}
                          </button>
                        ) : (
                          <button
                            className="zf-ext-btn primary"
                            disabled={isBusy}
                            onClick={() => installSkill(item)}
                          >
                            {isBusy ? 'Installing…' : 'Install'}
                          </button>
                        )}
                      </div>
                    </div>
                  );
                })}
                {filteredCatalog.length === 0 && (
                  <p className="zf-ext-empty">No skills match this filter.</p>
                )}
              </div>
            </section>
          </>
        ) : (
          <>
            {servers.length > 0 && (
              <section className="zf-ext-section">
                <div className="zf-ext-section-head">
                  <h2 className="zf-ext-section-title">Installed</h2>
                  <span className="zf-ext-section-count">{servers.length}</span>
                </div>
                <div className="zf-ext-rows">
                  {filteredServers.map((server) => {
                    const isRemoving = busy === `mcp-remove:${server.id}`;
                    return (
                      <div className="zf-ext-row" key={server.id}>
                        <div className="zf-ext-row-main">
                          <span className="zf-ext-row-name">{server.name}</span>
                          <span className="zf-ext-row-sub">
                            {[server.command, ...server.args].join(' ')}
                          </span>
                        </div>
                        <div className="zf-ext-row-actions">
                          <button
                            className="zf-ext-linkbtn"
                            disabled={isRemoving}
                            onClick={() => removeMcpServer(server)}
                          >
                            {isRemoving ? 'Removing…' : 'Remove'}
                          </button>
                        </div>
                      </div>
                    );
                  })}
                  {filteredServers.length === 0 && (
                    <p
                      className="zf-ext-empty"
                      style={{ padding: 12, textAlign: 'left' }}
                    >
                      No installed MCP servers match “{query.trim()}”.
                    </p>
                  )}
                </div>
              </section>
            )}

            {showMcpForm && (
              <div className="zf-ext-form">
                <div className="zf-ext-form-row">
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
                    className="zf-ext-btn primary"
                    style={{ marginLeft: 0 }}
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
                    className="zf-ext-btn"
                    style={{ marginLeft: 0 }}
                    onClick={() => setShowMcpForm(false)}
                  >
                    Cancel
                  </button>
                </div>
              </div>
            )}

            <section className="zf-ext-section">
              <div className="zf-ext-section-head">
                <h2 className="zf-ext-section-title">Recommended MCPs</h2>
                <span className="zf-ext-section-count">
                  {filteredPresets.length}/{recommendedPresets.length}
                </span>
                <span className="zf-ext-section-hint">
                  One-click install for zero-config servers; inline key entry
                  for the rest.
                </span>
              </div>
              <CategoryPills
                categories={presetCats}
                active={activePresetCategory}
                onChange={setPresetCategory}
              />
              <div className="zf-grid-2">
                {filteredPresets.map((preset) => (
                  <PresetCard
                    key={preset.name}
                    preset={preset}
                    installed={installedServerNames.has(
                      preset.name.toLowerCase()
                    )}
                    installing={busy === `mcp:${preset.name}`}
                    expanded={expandedPreset === preset.name}
                    envDrafts={presetEnvDrafts}
                    onEnvChange={(name, value) =>
                      setPresetEnvDrafts((prev) => ({
                        ...prev,
                        [`${preset.name}:${name}`]: value,
                      }))
                    }
                    onToggle={() => togglePresetDrawer(preset)}
                    onInstall={() => void installPreset(preset)}
                  />
                ))}
                {filteredPresets.length === 0 && (
                  <p className="zf-ext-empty">
                    No recommended MCP servers match this filter.
                  </p>
                )}
              </div>
            </section>

            <section className="zf-ext-section">
              <McpRegistryPanel
                onImported={() => load(true)}
                installedNames={installedServerNames}
              />
            </section>
          </>
        )}
      </div>
    </div>
  );
}

export default ExtensionsView;
