import { useEffect, useMemo, useState } from 'react';
import {
  api,
  isZeroConfigPreset,
  presetEnvRequirements,
  type McpPreset,
  type McpServerInfo,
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

type SubTab = 'discover' | 'skills' | 'mcp';

const MONO_FONT = '"SF Mono", ui-monospace, monospace';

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
    <div
      className="zf-ext-card"
      style={
        expanded
          ? { borderColor: 'var(--accent)', background: 'var(--surface-hover)' }
          : undefined
      }
    >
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
          display: 'flex',
          alignItems: 'center',
          gap: 8,
          flexWrap: 'wrap',
        }}
      >
        {preset.featured && (
          <span
            className="zf-ext-tag"
            style={{
              color: 'var(--accent)',
              background: 'var(--accent-soft)',
              whiteSpace: 'nowrap',
            }}
          >
            ★ Featured
          </span>
        )}
        {needsKey ? (
          <span
            className="zf-ext-tag"
            style={{ whiteSpace: 'nowrap', color: 'var(--text-primary)' }}
          >
            Needs API Key
          </span>
        ) : (
          <span
            className="zf-ext-tag"
            style={{
              whiteSpace: 'nowrap',
              color: 'var(--diff-add-text)',
              background: 'var(--diff-add-bg)',
            }}
          >
            Zero-config
          </span>
        )}
        {host && (
          <a
            href={preset.homepage}
            target="_blank"
            rel="noreferrer noopener"
            style={{
              marginLeft: 'auto',
              fontSize: 11.5,
              color: 'var(--accent)',
              textDecoration: 'none',
            }}
            onClick={(e) => e.stopPropagation()}
          >
            {host} ↗
          </a>
        )}
      </div>
      <div
        style={{
          fontSize: 11,
          color: 'var(--text-muted)',
          fontFamily: MONO_FONT,
          overflow: 'hidden',
          textOverflow: 'ellipsis',
          whiteSpace: 'nowrap',
        }}
      >
        {[preset.command, ...(preset.args ?? [])].join(' ')}
      </div>
      {expanded && needsKey && (
        <div
          style={{
            display: 'flex',
            flexDirection: 'column',
            gap: 8,
            padding: 10,
            borderRadius: 8,
            background: 'var(--surface-active)',
            border: '1px solid var(--border-color)',
          }}
        >
          <div style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>
            Enter your {envVars.length > 1 ? 'keys' : 'key'} to run this server.
            Stored locally on this device.
          </div>
          {envVars.map((name) => (
            <div
              key={name}
              style={{ display: 'flex', flexDirection: 'column', gap: 3 }}
            >
              <label
                style={{
                  fontSize: 11,
                  fontWeight: 500,
                  color: 'var(--text-secondary)',
                  fontFamily: MONO_FONT,
                }}
              >
                {name}{' '}
                <span style={{ color: 'var(--text-muted)' }}>(required)</span>
              </label>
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
                style={{
                  padding: '6px 9px',
                  borderRadius: 7,
                  border: '1px solid var(--border-color)',
                  background: 'var(--surface-bg)',
                  color: 'var(--text-primary)',
                  fontFamily: MONO_FONT,
                  fontSize: 12,
                  outline: 'none',
                }}
              />
            </div>
          ))}
          <div className="zf-ext-actions" style={{ paddingTop: 2 }}>
            <button
              className="zf-btn primary"
              disabled={installing || missingEnv}
              onClick={onInstall}
            >
              {installing ? 'Installing…' : 'Save & Install'}
            </button>
            <button
              className="zf-btn"
              disabled={installing}
              onClick={onToggle}
            >
              Cancel
            </button>
          </div>
        </div>
      )}
      <div className="zf-ext-actions" style={{ alignItems: 'center' }}>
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
        ) : needsKey && expanded ? (
          <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
            Fill in {envVars.join(', ')} above to install.
          </span>
        ) : (
          <button
            className="zf-btn primary"
            disabled={installing}
            onClick={onToggle}
          >
            {installing ? 'Installing…' : needsKey ? 'Set API Key…' : '+ Install'}
          </button>
        )}
      </div>
    </div>
  );
}

function RecommendedMcpSection({
  presets,
  categories,
  activeCategory,
  onCategoryChange,
  installedNames,
  busy,
  expandedPreset,
  envDrafts,
  onEnvChange,
  onToggle,
  onInstall,
  filterNote,
}: {
  presets: McpPreset[];
  categories: string[];
  activeCategory: string;
  onCategoryChange: (cat: string) => void;
  installedNames: Set<string>;
  busy: string | null;
  expandedPreset: string | null;
  envDrafts: Record<string, string>;
  onEnvChange: (presetName: string, name: string, value: string) => void;
  onToggle: (preset: McpPreset) => void;
  onInstall: (preset: McpPreset) => void;
  filterNote: string;
}) {
  return (
    <>
      {filterNote && (
        <div
          style={{
            fontSize: 11.5,
            color: 'var(--text-muted)',
            marginBottom: 10,
          }}
        >
          {filterNote}
        </div>
      )}
      <div
        style={{
          display: 'flex',
          gap: 6,
          flexWrap: 'wrap',
          marginBottom: 12,
        }}
      >
        {categories.map((cat) => (
          <button
            key={cat}
            onClick={() => onCategoryChange(cat)}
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
            {cat === FEATURED_CATEGORY ? `★ ${cat}` : cat}
          </button>
        ))}
      </div>
      <div className="zf-grid-2">
        {presets.map((preset) => {
          const installed = installedNames.has(preset.name.toLowerCase());
          const isBusy = busy === `mcp:${preset.name}`;
          return (
            <PresetCard
              key={preset.name}
              preset={preset}
              installed={installed}
              installing={isBusy}
              expanded={expandedPreset === preset.name}
              envDrafts={envDrafts}
              onEnvChange={(name, value) =>
                onEnvChange(preset.name, name, value)
              }
              onToggle={() => onToggle(preset)}
              onInstall={() => onInstall(preset)}
            />
          );
        })}
        {presets.length === 0 && (
          <p style={{ color: 'var(--text-muted)', gridColumn: '1 / -1' }}>
            No connectors match this filter.
          </p>
        )}
      </div>
    </>
  );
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

  const [presetCategory, setPresetCategory] = useState('All');
  const [expandedPreset, setExpandedPreset] = useState<string | null>(null);
  const [presetEnvDrafts, setPresetEnvDrafts] = useState<Record<string, string>>({});
  const [notice, setNotice] = useState<string | null>(null);

  const load = async (silent = false) => {
    if (!silent) setLoading(true);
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

  const clickPreset = (preset: McpPreset) => {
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
          One-click curated skills, recommended MCP servers, and live search
          across the official MCP Registry.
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

        {notice && (
          <div
            style={{
              display: 'flex',
              alignItems: 'center',
              gap: 8,
              padding: '8px 12px',
              borderRadius: 10,
              marginBottom: 14,
              border: '1px solid var(--accent)',
              background: 'var(--accent-soft)',
              color: 'var(--accent)',
              fontSize: 12,
            }}
          >
            <span style={{ flex: 1 }}>✓ {notice}</span>
            <button
              onClick={() => setNotice(null)}
              style={{
                background: 'transparent',
                border: 'none',
                color: 'inherit',
                cursor: 'pointer',
                fontSize: 14,
                lineHeight: 1,
                padding: 0,
              }}
              aria-label="Dismiss"
            >
              ×
            </button>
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
                alignItems: 'baseline',
                justifyContent: 'space-between',
                gap: 10,
                flexWrap: 'wrap',
                marginBottom: 6,
              }}
            >
              <h2 style={{ fontSize: 14, fontWeight: 600, margin: 0 }}>
                Recommended MCP Servers{' '}
                <span style={{ fontWeight: 400, color: 'var(--text-muted)' }}>
                  ({filteredPresets.length}/{recommendedPresets.length})
                </span>
              </h2>
              <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                For live community servers, open the MCP Connectors tab.
              </span>
            </div>

            <RecommendedMcpSection
              presets={filteredPresets}
              categories={presetCats}
              activeCategory={activePresetCategory}
              onCategoryChange={setPresetCategory}
              installedNames={installedServerNames}
              busy={busy}
              expandedPreset={expandedPreset}
              envDrafts={presetEnvDrafts}
              onEnvChange={(presetName, name, value) =>
                setPresetEnvDrafts((prev) => ({
                  ...prev,
                  [`${presetName}:${name}`]: value,
                }))
              }
              onToggle={clickPreset}
              onInstall={(preset) => void installPreset(preset)}
              filterNote={
                q
                  ? `Filtered by “${query.trim()}” — clear the search box to see all ${recommendedPresets.length} presets.`
                  : ''
              }
            />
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
            <div style={{ marginBottom: 24 }}>
              <div
                style={{
                  display: 'flex',
                  alignItems: 'baseline',
                  justifyContent: 'space-between',
                  gap: 10,
                  flexWrap: 'wrap',
                  marginBottom: 8,
                }}
              >
                <h2 style={{ fontSize: 14, fontWeight: 600, margin: 0 }}>
                  Recommended MCP Servers{' '}
                  <span style={{ fontWeight: 400, color: 'var(--text-muted)' }}>
                    ({filteredPresets.length}/{recommendedPresets.length})
                  </span>
                </h2>
                <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                  Curated presets — one click for zero-config, inline key entry for the rest.
                </span>
              </div>
              <RecommendedMcpSection
                presets={filteredPresets}
                categories={presetCats}
                activeCategory={activePresetCategory}
                onCategoryChange={setPresetCategory}
                installedNames={installedServerNames}
                busy={busy}
                expandedPreset={expandedPreset}
                envDrafts={presetEnvDrafts}
                onEnvChange={(presetName, name, value) =>
                  setPresetEnvDrafts((prev) => ({
                    ...prev,
                    [`${presetName}:${name}`]: value,
                  }))
                }
                onToggle={clickPreset}
                onInstall={(preset) => void installPreset(preset)}
                filterNote={
                  q
                    ? `Filtered by “${query.trim()}” — clear the search box to see all ${recommendedPresets.length} presets.`
                    : ''
                }
              />
            </div>

            <McpRegistryPanel
              onImported={() => load(true)}
              installedNames={installedServerNames}
            />

            <div
              style={{
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: 10,
                flexWrap: 'wrap',
                marginBottom: 10,
              }}
            >
              <h2 style={{ fontSize: 14, fontWeight: 600, margin: 0 }}>
                Installed MCP Connectors ({servers.length})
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
                      fontFamily: MONO_FONT,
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
                  No MCP connectors installed yet. Install a recommended server
                  or search the registry above.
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
