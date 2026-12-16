import { useEffect, useMemo, useState } from 'react';
import {
  api,
  getToken,
  setToken,
  type ModelConfig,
  type PairingInfo,
  type ThemeId,
  type WebConfig,
} from '../api';

export interface SettingsModalProps {
  open: boolean;
  onClose: () => void;
  theme?: ThemeId;
  onThemeChange?: (theme: ThemeId) => void;
  deviceToken?: string;
  onDeviceTokenChange?: (token: string) => void;
}

type SectionId = 'appearance' | 'models' | 'web-search' | 'devices';

const THEME_KEY = 'zf_theme';

const THEMES: Array<{
  id: ThemeId;
  label: string;
  colors: [string, string, string];
}> = [
  { id: 'warm-cream', label: 'Warm Cream', colors: ['#E9ECD9', '#F7F8F3', '#2D6A4F'] },
  { id: 'obsidian', label: 'Obsidian Dark', colors: ['#111216', '#14161D', '#60A5FA'] },
  { id: 'midnight', label: 'Midnight Slate', colors: ['#131C31', '#16203A', '#7C9BFF'] },
  { id: 'pure-light', label: 'Pure Light', colors: ['#F4F5F7', '#FFFFFF', '#2563EB'] },
];

const REASONING_EFFORTS: Array<{ value: string; label: string }> = [
  { value: 'off', label: 'Off' },
  { value: 'auto', label: 'Auto' },
  { value: 'low', label: 'Low' },
  { value: 'medium', label: 'Medium' },
  { value: 'high', label: 'High' },
  { value: 'xhigh', label: 'Extra High' },
  { value: 'max', label: 'Max' },
];

const NAV: Array<{ id: SectionId; label: string }> = [
  { id: 'appearance', label: 'Appearance' },
  { id: 'models', label: 'Models' },
  { id: 'web-search', label: 'Web Search' },
  { id: 'devices', label: 'Devices' },
];

interface ProfileDraft {
  id: string;
  provider: string;
  base_url: string;
  api_key: string;
  model: string;
}

function normalizeProfile(raw: Record<string, unknown>, index: number): ProfileDraft {
  const pick = (...keys: string[]): string => {
    for (const key of keys) {
      const value = raw[key];
      if (typeof value === 'string' && value) return value;
    }
    return '';
  };
  return {
    id: pick('id', 'name') || `profile-${index + 1}`,
    provider: pick('provider'),
    base_url: pick('base_url', 'baseUrl'),
    api_key: pick('api_key', 'apiKey'),
    model: pick('model'),
  };
}

function applyTheme(id: ThemeId) {
  document.documentElement.dataset.theme = id;
  try {
    localStorage.setItem(THEME_KEY, id);
  } catch {
    /* ignore */
  }
}

export function SettingsModal({
  open,
  onClose,
  theme,
  onThemeChange,
  deviceToken,
  onDeviceTokenChange,
}: SettingsModalProps) {
  const [section, setSection] = useState<SectionId>('appearance');
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const [activeTheme, setActiveTheme] = useState<ThemeId>(() => {
    if (theme) return theme;
    try {
      const stored = localStorage.getItem(THEME_KEY);
      if (stored === 'warm-cream' || stored === 'obsidian' || stored === 'midnight' || stored === 'pure-light') {
        return stored;
      }
    } catch {
      /* ignore */
    }
    return 'warm-cream';
  });

  const [profiles, setProfiles] = useState<ProfileDraft[]>([]);
  const [activeProfileId, setActiveProfileId] = useState<string>('');
  const [reasoningEffort, setReasoningEffort] = useState<string>('auto');
  const [modelsLoading, setModelsLoading] = useState(false);
  const [modelsSaving, setModelsSaving] = useState(false);
  const [testing, setTesting] = useState(false);

  const [web, setWeb] = useState<
    Pick<WebConfig, 'searxng_url' | 'exa_api_key' | 'tavily_api_key' | 'brave_api_key'>
  >({
    searxng_url: '',
    exa_api_key: '',
    tavily_api_key: '',
    brave_api_key: '',
  });
  const [webSaving, setWebSaving] = useState(false);

  const [tokenInput, setTokenInput] = useState(() => deviceToken ?? getToken());
  const [pairing, setPairing] = useState<PairingInfo | null>(null);
  const [pairingLoading, setPairingLoading] = useState(false);

  const currentProfile = useMemo(
    () => profiles.find((p) => p.id === activeProfileId) ?? profiles[0],
    [profiles, activeProfileId]
  );

  useEffect(() => {
    if (!open) return;
    setError(null);
    setNotice(null);
    setTokenInput(deviceToken ?? getToken());

    const loadModels = async () => {
      setModelsLoading(true);
      try {
        const cfg: ModelConfig = await api.getModelConfig();
        const list = Array.isArray(cfg.profiles)
          ? cfg.profiles.map((raw, i) => normalizeProfile(raw ?? {}, i))
          : [];
        setProfiles(list);
        setActiveProfileId(cfg.active_profile ?? list[0]?.id ?? '');
        setReasoningEffort(cfg.reasoning_effort ?? 'auto');
      } catch (err) {
        setError(err instanceof Error ? err.message : String(err));
      } finally {
        setModelsLoading(false);
      }
    };

    const loadWeb = async () => {
      try {
        const cfg = await api.getWebConfig();
        setWeb({
          searxng_url: cfg.searxng_url ?? '',
          exa_api_key: cfg.exa_api_key ?? '',
          tavily_api_key: cfg.tavily_api_key ?? '',
          brave_api_key: cfg.brave_api_key ?? '',
        });
      } catch (err) {
        setError(err instanceof Error ? err.message : String(err));
      }
    };

    void loadModels();
    void loadWeb();
  }, [open, deviceToken]);

  if (!open) return null;

  const selectTheme = (id: ThemeId) => {
    setActiveTheme(id);
    applyTheme(id);
    onThemeChange?.(id);
  };

  const updateProfile = (id: string, patch: Partial<ProfileDraft>) => {
    setProfiles((prev) =>
      prev.map((p) => (p.id === id ? { ...p, ...patch } : p))
    );
  };

  const saveModels = async () => {
    setModelsSaving(true);
    setError(null);
    setNotice(null);
    try {
      const payload: ModelConfig = {
        profiles: profiles.map((p) => ({
          id: p.id,
          provider: p.provider,
          base_url: p.base_url,
          api_key: p.api_key,
          model: p.model,
        })),
        active_profile: activeProfileId || profiles[0]?.id,
        reasoning_effort: reasoningEffort,
      };
      await api.setModelConfig(payload);
      setNotice('Model configuration saved.');
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setModelsSaving(false);
    }
  };

  const testConnection = async () => {
    setTesting(true);
    setError(null);
    setNotice(null);
    try {
      const res = await api.testModelConfig(currentProfile?.id);
      if (res.ok) {
        setNotice(res.reply ? `Connection OK: ${res.reply}` : 'Connection OK.');
      } else {
        setError(res.error || 'Connection test failed.');
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setTesting(false);
    }
  };

  const saveWeb = async () => {
    setWebSaving(true);
    setError(null);
    setNotice(null);
    try {
      await api.setWebConfig(web);
      setNotice('Web search configuration saved.');
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setWebSaving(false);
    }
  };

  const generatePairing = async () => {
    setPairingLoading(true);
    setError(null);
    setNotice(null);
    try {
      const info = await api.pairingStart();
      setPairing(info);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setPairingLoading(false);
    }
  };

  const saveDeviceToken = () => {
    setToken(tokenInput.trim());
    onDeviceTokenChange?.(tokenInput.trim());
    setNotice(tokenInput.trim() ? 'Device token saved.' : 'Device token cleared.');
  };

  const qrSvg = typeof pairing?.qr_svg === 'string' ? pairing.qr_svg : null;
  // Render the server-provided SVG as an image source rather than raw HTML
  // so untrusted markup/scripts can never execute inside the renderer.
  const qrSrc = qrSvg
    ? `data:image/svg+xml;charset=utf-8,${encodeURIComponent(qrSvg)}`
    : null;
  const lanUrls = Array.isArray(pairing?.lan_urls)
    ? pairing.lan_urls.map(String)
    : typeof pairing?.lan_url === 'string'
      ? [pairing.lan_url]
      : [];

  return (
    <div
      className="zf-modal-backdrop"
      onClick={onClose}
      role="dialog"
      aria-modal="true"
      aria-label="Settings"
    >
      <div className="zf-modal" onClick={(e) => e.stopPropagation()}>
        <nav className="zf-modal-nav">
          <div
            style={{
              fontSize: 11,
              fontWeight: 600,
              letterSpacing: '0.06em',
              textTransform: 'uppercase',
              color: 'var(--text-muted)',
              padding: '4px 10px 8px',
            }}
          >
            Settings
          </div>
          {NAV.map((item) => (
            <button
              key={item.id}
              className={`zf-modal-nav-item ${section === item.id ? 'active' : ''}`}
              onClick={() => {
                setSection(item.id);
                setNotice(null);
                setError(null);
              }}
            >
              {item.label}
            </button>
          ))}
          <div className="zf-rail-spacer" />
          <button className="zf-modal-nav-item" onClick={onClose}>
            Close
          </button>
        </nav>

        <div className="zf-modal-content">
          {error && (
            <div
              style={{
                padding: '8px 10px',
                borderRadius: 8,
                marginBottom: 12,
                fontSize: 12.5,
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
                padding: '8px 10px',
                borderRadius: 8,
                marginBottom: 12,
                fontSize: 12.5,
                border: '1px solid var(--accent)',
                background: 'var(--accent-soft)',
                color: 'var(--accent)',
              }}
            >
              {notice}
            </div>
          )}

          {section === 'appearance' && (
            <>
              <h2 className="zf-modal-title">Appearance</h2>
              <p
                style={{
                  fontSize: 12.5,
                  color: 'var(--text-secondary)',
                  margin: '0 0 14px',
                }}
              >
                Pick a visual theme. Changes apply instantly and persist across
                restarts.
              </p>
              <div className="zf-theme-row">
                {THEMES.map((t) => (
                  <button
                    key={t.id}
                    className={`zf-theme-card ${activeTheme === t.id ? 'active' : ''}`}
                    onClick={() => selectTheme(t.id)}
                    style={{ textAlign: 'left' }}
                  >
                    <span className="zf-theme-swatch">
                      <span style={{ background: t.colors[0] }} />
                      <span style={{ background: t.colors[1] }} />
                      <span style={{ background: t.colors[2] }} />
                    </span>
                    <span>
                      <span style={{ display: 'block', fontWeight: 600, fontSize: 13 }}>
                        {t.label}
                      </span>
                      <span
                        style={{
                          display: 'block',
                          fontSize: 11,
                          color: 'var(--text-muted)',
                        }}
                      >
                        {activeTheme === t.id ? 'Active' : 'Click to apply'}
                      </span>
                    </span>
                  </button>
                ))}
              </div>
            </>
          )}

          {section === 'models' && (
            <>
              <h2 className="zf-modal-title">Models</h2>
              {modelsLoading ? (
                <p style={{ color: 'var(--text-secondary)' }}>Loading profiles…</p>
              ) : (
                <>
                  <div className="zf-field">
                    <label>Profile</label>
                    <div style={{ display: 'flex', gap: 8 }}>
                      <select
                        value={activeProfileId}
                        onChange={(e) => setActiveProfileId(e.target.value)}
                        style={{ flex: 1 }}
                      >
                        {profiles.length === 0 && (
                          <option value="">Default profile</option>
                        )}
                        {profiles.map((p) => (
                          <option key={p.id} value={p.id}>
                            {p.id}
                          </option>
                        ))}
                      </select>
                      <button
                        className="zf-btn"
                        onClick={() => {
                          const id = `profile-${profiles.length + 1}`;
                          setProfiles((prev) => [
                            ...prev,
                            { id, provider: '', base_url: '', api_key: '', model: '' },
                          ]);
                          setActiveProfileId(id);
                        }}
                      >
                        + Add
                      </button>
                    </div>
                  </div>

                  {currentProfile && (
                    <>
                      <div className="zf-field">
                        <label>Provider</label>
                        <input
                          value={currentProfile.provider}
                          onChange={(e) =>
                            updateProfile(currentProfile.id, { provider: e.target.value })
                          }
                          placeholder="anthropic / openai / openrouter"
                        />
                      </div>
                      <div className="zf-field">
                        <label>Base URL</label>
                        <input
                          value={currentProfile.base_url}
                          onChange={(e) =>
                            updateProfile(currentProfile.id, { base_url: e.target.value })
                          }
                          placeholder="https://api.example.com/v1"
                        />
                      </div>
                      <div className="zf-field">
                        <label>API Key</label>
                        <input
                          type="password"
                          value={currentProfile.api_key}
                          onChange={(e) =>
                            updateProfile(currentProfile.id, { api_key: e.target.value })
                          }
                          placeholder="sk-…"
                        />
                      </div>
                      <div className="zf-field">
                        <label>Model</label>
                        <input
                          value={currentProfile.model}
                          onChange={(e) =>
                            updateProfile(currentProfile.id, { model: e.target.value })
                          }
                          placeholder="claude-sonnet-4-5"
                        />
                      </div>
                    </>
                  )}

                  <div className="zf-field">
                    <label>Reasoning Effort</label>
                    <select
                      value={reasoningEffort}
                      onChange={(e) => setReasoningEffort(e.target.value)}
                    >
                      {REASONING_EFFORTS.map((effort) => (
                        <option key={effort.value} value={effort.value}>
                          {effort.label}
                        </option>
                      ))}
                    </select>
                  </div>

                  <div style={{ display: 'flex', gap: 8, marginTop: 8 }}>
                    <button
                      className="zf-btn"
                      disabled={testing || !currentProfile}
                      onClick={testConnection}
                    >
                      {testing ? 'Testing…' : 'Test Connection'}
                    </button>
                    <button
                      className="zf-btn primary"
                      disabled={modelsSaving}
                      onClick={saveModels}
                    >
                      {modelsSaving ? 'Saving…' : 'Save'}
                    </button>
                  </div>
                </>
              )}
            </>
          )}

          {section === 'web-search' && (
            <>
              <h2 className="zf-modal-title">Web Search</h2>
              <div className="zf-field">
                <label>SearXNG URL</label>
                <input
                  value={web.searxng_url}
                  onChange={(e) =>
                    setWeb((prev) => ({ ...prev, searxng_url: e.target.value }))
                  }
                  placeholder="http://localhost:8080/search"
                />
              </div>
              <div className="zf-field">
                <label>Exa API Key</label>
                <input
                  type="password"
                  value={web.exa_api_key}
                  onChange={(e) =>
                    setWeb((prev) => ({ ...prev, exa_api_key: e.target.value }))
                  }
                  placeholder="exa_…"
                />
              </div>
              <div className="zf-field">
                <label>Tavily API Key</label>
                <input
                  type="password"
                  value={web.tavily_api_key}
                  onChange={(e) =>
                    setWeb((prev) => ({ ...prev, tavily_api_key: e.target.value }))
                  }
                  placeholder="tvly-…"
                />
              </div>
              <div className="zf-field">
                <label>Brave API Key</label>
                <input
                  type="password"
                  value={web.brave_api_key}
                  onChange={(e) =>
                    setWeb((prev) => ({ ...prev, brave_api_key: e.target.value }))
                  }
                  placeholder="BSA…"
                />
              </div>
              <div style={{ display: 'flex', gap: 8, marginTop: 8 }}>
                <button
                  className="zf-btn primary"
                  disabled={webSaving}
                  onClick={saveWeb}
                >
                  {webSaving ? 'Saving…' : 'Save'}
                </button>
              </div>
            </>
          )}

          {section === 'devices' && (
            <>
              <h2 className="zf-modal-title">Devices</h2>
              <p
                style={{
                  fontSize: 12.5,
                  color: 'var(--text-secondary)',
                  margin: '0 0 14px',
                }}
              >
                Pair mobile or remote clients with this desktop runtime.
              </p>

              <div style={{ display: 'flex', gap: 8, marginBottom: 16 }}>
                <button
                  className="zf-btn primary"
                  disabled={pairingLoading}
                  onClick={generatePairing}
                >
                  {pairingLoading ? 'Generating…' : 'Generate Pairing QR'}
                </button>
              </div>

              {pairing && (
                <div
                  style={{
                    display: 'flex',
                    gap: 18,
                    alignItems: 'flex-start',
                    flexWrap: 'wrap',
                    padding: 14,
                    border: '1px solid var(--border-color)',
                    borderRadius: 12,
                    background: 'var(--surface-bg)',
                    marginBottom: 16,
                  }}
                >
                  {qrSrc && (
                    <div
                      style={{
                        width: 180,
                        height: 180,
                        background: '#FFFFFF',
                        borderRadius: 10,
                        padding: 8,
                        border: '1px solid var(--border-color)',
                      }}
                    >
                      <img
                        src={qrSrc}
                        alt="Pairing QR code"
                        style={{
                          width: '100%',
                          height: '100%',
                          display: 'block',
                          objectFit: 'contain',
                        }}
                      />
                    </div>
                  )}
                  <div style={{ flex: 1, minWidth: 200 }}>
                    {pairing.code && (
                      <div style={{ marginBottom: 10 }}>
                        <div
                          style={{
                            fontSize: 11,
                            color: 'var(--text-muted)',
                            marginBottom: 2,
                          }}
                        >
                          Pairing Code
                        </div>
                        <div
                          style={{
                            fontSize: 26,
                            fontWeight: 700,
                            letterSpacing: '0.18em',
                            fontFamily: '"SF Mono", ui-monospace, monospace',
                          }}
                        >
                          {String(pairing.code)}
                        </div>
                      </div>
                    )}
                    {lanUrls.length > 0 && (
                      <div style={{ marginBottom: 10 }}>
                        <div
                          style={{
                            fontSize: 11,
                            color: 'var(--text-muted)',
                            marginBottom: 4,
                          }}
                        >
                          LAN URLs
                        </div>
                        {lanUrls.map((url) => (
                          <div
                            key={url}
                            style={{
                              fontSize: 12,
                              fontFamily: '"SF Mono", ui-monospace, monospace',
                              color: 'var(--text-secondary)',
                              wordBreak: 'break-all',
                            }}
                          >
                            {url}
                          </div>
                        ))}
                      </div>
                    )}
                    {pairing.expires_at && (
                      <div style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                        Expires: {String(pairing.expires_at)}
                      </div>
                    )}
                  </div>
                </div>
              )}

              <div className="zf-field">
                <label>Local Device Token</label>
                <div style={{ display: 'flex', gap: 8 }}>
                  <input
                    style={{ flex: 1 }}
                    value={tokenInput}
                    onChange={(e) => setTokenInput(e.target.value)}
                    placeholder="Paste device token…"
                  />
                  <button className="zf-btn primary" onClick={saveDeviceToken}>
                    Save
                  </button>
                </div>
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
}

export default SettingsModal;
