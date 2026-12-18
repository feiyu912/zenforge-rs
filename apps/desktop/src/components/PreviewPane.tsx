import { useEffect, useMemo, useState } from 'react';
import {
  ExternalLink,
  Monitor,
  RefreshCw,
  Smartphone,
  Tablet,
} from 'lucide-react';

/** Extracts local dev-server URLs from arbitrary text (assistant messages, tool output). */
export function extractLocalPreviewUrls(text: string): string[] {
  if (!text) return [];
  const re = /https?:\/\/(localhost|127\.0\.0\.1|0\.0\.0\.0):\d+[^\s)"'<>]*/gi;
  const found: string[] = [];
  const seen = new Set<string>();
  let match: RegExpExecArray | null;
  while ((match = re.exec(text)) !== null) {
    const raw = match[0].replace(/[.,;:!?]+$/, '');
    const normalized = raw.replace(/^(https?:\/\/)(?:127\.0\.0\.1|0\.0\.0\.0)/i, '$1localhost');
    if (seen.has(normalized)) continue;
    seen.add(normalized);
    found.push(normalized);
  }
  return found;
}

type ViewportId = 'desktop' | 'tablet' | 'mobile';

const VIEWPORTS: Array<{ id: ViewportId; label: string; width?: number; icon: typeof Monitor }> = [
  { id: 'desktop', label: 'Desktop', icon: Monitor },
  { id: 'tablet', label: 'Tablet 768px', width: 768, icon: Tablet },
  { id: 'mobile', label: 'Mobile 390px', width: 390, icon: Smartphone },
];

function normalizeUrl(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return '';
  if (/^https?:\/\//i.test(trimmed)) return trimmed;
  return `http://${trimmed}`;
}

export function PreviewPane({
  url,
  onUrlChange,
  detectedUrls,
}: {
  url: string | null;
  onUrlChange: (url: string) => void;
  detectedUrls: string[];
}) {
  const [draft, setDraft] = useState(url ?? '');
  const [viewport, setViewport] = useState<ViewportId>('desktop');
  const [reloadKey, setReloadKey] = useState(0);
  const [dropdownOpen, setDropdownOpen] = useState(false);

  useEffect(() => {
    setDraft(url ?? '');
  }, [url]);

  const activeViewport = VIEWPORTS.find((v) => v.id === viewport) ?? VIEWPORTS[0];
  const uniqueDetected = useMemo(() => {
    const list = [...detectedUrls];
    if (url && !list.includes(url)) list.unshift(url);
    return Array.from(new Set(list)).slice(0, 8);
  }, [detectedUrls, url]);

  const go = (next?: string) => {
    const target = normalizeUrl(next ?? draft);
    if (!target) return;
    setDraft(target);
    setDropdownOpen(false);
    onUrlChange(target);
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 8, height: '100%', minHeight: 0 }}>
      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          gap: 6,
          padding: '4px 4px 0',
        }}
      >
        <span
          style={{
            fontSize: 11,
            fontWeight: 600,
            color: 'var(--text-muted)',
            textTransform: 'uppercase',
            letterSpacing: '0.06em',
          }}
        >
          Preview
        </span>
        <div style={{ flex: 1 }} />
        <div style={{ display: 'inline-flex', gap: 3 }}>
          {VIEWPORTS.map((v) => {
            const active = v.id === viewport;
            const Icon = v.icon;
            return (
              <button
                key={v.id}
                type="button"
                onClick={() => setViewport(v.id)}
                title={v.label}
                aria-label={v.label}
                style={{
                  display: 'inline-flex',
                  alignItems: 'center',
                  gap: 4,
                  padding: '4px 7px',
                  borderRadius: 7,
                  border: '1px solid var(--border-color)',
                  background: active ? 'var(--surface-active)' : 'var(--surface-bg)',
                  color: active ? 'var(--text-primary)' : 'var(--text-muted)',
                  fontSize: 11,
                  fontWeight: active ? 600 : 500,
                  cursor: 'pointer',
                }}
              >
                <Icon size={12} />
              </button>
            );
          })}
        </div>
      </div>

      <div style={{ position: 'relative', display: 'flex', gap: 6 }}>
        <input
          type="text"
          value={draft}
          placeholder="http://localhost:5173"
          onChange={(e) => setDraft(e.target.value)}
          onFocus={() => setDropdownOpen(true)}
          onKeyDown={(e) => {
            if (e.key === 'Enter') {
              e.preventDefault();
              go();
            }
            if (e.key === 'Escape') setDropdownOpen(false);
          }}
          style={{
            flex: 1,
            minWidth: 0,
            padding: '6px 9px',
            borderRadius: 8,
            border: '1px solid var(--border-color)',
            background: 'var(--surface-bg)',
            color: 'var(--text-primary)',
            fontSize: 12,
            fontFamily: '"SF Mono", ui-monospace, Menlo, Consolas, monospace',
          }}
        />
        <button
          type="button"
          className="zf-icon-btn"
          onClick={() => {
            if (!url) return;
            setReloadKey((k) => k + 1);
          }}
          title="Reload preview"
          aria-label="Reload preview"
          disabled={!url}
        >
          <RefreshCw size={14} />
        </button>
        <button
          type="button"
          className="zf-icon-btn"
          onClick={() => {
            if (!url) return;
            window.open(url, '_blank', 'noopener,noreferrer');
          }}
          title="Open in browser"
          aria-label="Open in browser"
          disabled={!url}
        >
          <ExternalLink size={14} />
        </button>

        {dropdownOpen && uniqueDetected.length > 0 && (
          <>
            <div
              style={{ position: 'fixed', inset: 0, zIndex: 40 }}
              onClick={() => setDropdownOpen(false)}
            />
            <div
              style={{
                position: 'absolute',
                zIndex: 50,
                left: 0,
                right: 76,
                top: 'calc(100% + 4px)',
                background: 'var(--canvas-bg)',
                border: '1px solid var(--border-color)',
                borderRadius: 10,
                boxShadow: 'var(--shadow-pop)',
                padding: 4,
                display: 'flex',
                flexDirection: 'column',
                gap: 1,
              }}
            >
              {uniqueDetected.map((u) => (
                <button
                  key={u}
                  type="button"
                  onClick={() => go(u)}
                  style={{
                    textAlign: 'left',
                    padding: '5px 8px',
                    borderRadius: 7,
                    fontSize: 11.5,
                    color: 'var(--text-secondary)',
                    background: u === url ? 'var(--surface-active)' : 'transparent',
                    fontFamily: '"SF Mono", ui-monospace, Menlo, Consolas, monospace',
                    overflow: 'hidden',
                    textOverflow: 'ellipsis',
                    whiteSpace: 'nowrap',
                  }}
                >
                  {u}
                </button>
              ))}
            </div>
          </>
        )}
      </div>

      {uniqueDetected.length > 0 && (
        <div style={{ display: 'flex', flexWrap: 'wrap', gap: 5 }}>
          {uniqueDetected.map((u) => (
            <button
              key={u}
              type="button"
              onClick={() => go(u)}
              style={{
                padding: '3px 8px',
                borderRadius: 999,
                border: '1px solid var(--border-color)',
                background: u === url ? 'var(--accent-soft)' : 'var(--surface-bg)',
                color: u === url ? 'var(--accent)' : 'var(--text-secondary)',
                fontSize: 11,
                fontWeight: 550,
                cursor: 'pointer',
                maxWidth: '100%',
                overflow: 'hidden',
                textOverflow: 'ellipsis',
                whiteSpace: 'nowrap',
              }}
            >
              {u.replace(/^https?:\/\//, '')}
            </button>
          ))}
        </div>
      )}

      <div
        style={{
          flex: 1,
          minHeight: 240,
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'center',
          borderRadius: 12,
          border: '1px solid var(--border-color)',
          background: 'var(--surface-bg)',
          overflow: 'hidden',
        }}
      >
        {url ? (
          <iframe
            key={`${url}-${reloadKey}`}
            title="Live web preview"
            src={url}
            sandbox="allow-scripts allow-same-origin allow-forms allow-popups allow-modals"
            style={{
              width: activeViewport.width ? Math.min(activeViewport.width, 9999) : '100%',
              maxWidth: activeViewport.width ?? '100%',
              height: '100%',
              minHeight: 240,
              border: 'none',
              background: '#fff',
              display: 'block',
            }}
          />
        ) : (
          <div
            style={{
              display: 'flex',
              flexDirection: 'column',
              alignItems: 'center',
              gap: 10,
              padding: 24,
              textAlign: 'center',
              maxWidth: 280,
            }}
          >
            <Monitor size={26} color="var(--text-muted)" />
            <div style={{ fontSize: 13, fontWeight: 600, color: 'var(--text-primary)' }}>
              No preview selected
            </div>
            <div style={{ fontSize: 12, lineHeight: 1.5, color: 'var(--text-muted)' }}>
              Enter a local dev server URL above, or click a detected{' '}
              <code style={{ fontFamily: '"SF Mono", ui-monospace, monospace' }}>localhost</code> link
              from the chat. Works with Vite, Next, and any frontend on{' '}
              <code style={{ fontFamily: '"SF Mono", ui-monospace, monospace' }}>5173</code>,{' '}
              <code style={{ fontFamily: '"SF Mono", ui-monospace, monospace' }}>3000</code>,{' '}
              <code style={{ fontFamily: '"SF Mono", ui-monospace, monospace' }}>8080</code>.
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
