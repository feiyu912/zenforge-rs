import { useEffect, useState } from 'react';
import { Moon, Sun } from 'lucide-react';
import { ArchFlowTab, RustGoTab } from './components/ArchAndRustTabs';
import { CompareTab, StudyTab } from './components/CompareAndStudyTabs';

type Theme = 'warm-cream' | 'obsidian';

type TabKey = 'arch' | 'rustgo' | 'compare' | 'study';

const TABS: { key: TabKey; label: string }[] = [
  { key: 'arch', label: '架构与消息流' },
  { key: 'rustgo', label: 'Rust vs Go 实验室' },
  { key: 'compare', label: 'Codex / DSH 对标' },
  { key: 'study', label: '7 天打卡路线' },
];

const THEME_KEY = 'zf_learn_theme';

function readTheme(): Theme {
  try {
    return localStorage.getItem(THEME_KEY) === 'obsidian' ? 'obsidian' : 'warm-cream';
  } catch {
    return 'warm-cream';
  }
}

export default function App() {
  const [tab, setTab] = useState<TabKey>('arch');
  const [theme, setTheme] = useState<Theme>(readTheme);

  useEffect(() => {
    document.documentElement.dataset.theme = theme;
    try {
      localStorage.setItem(THEME_KEY, theme);
    } catch {
      // 存储不可用时仅保留内存状态
    }
  }, [theme]);

  const isDark = theme === 'obsidian';

  return (
    <div style={{ minHeight: '100%', background: 'var(--bg)', color: 'var(--text)' }}>
      <header className="top-nav">
        <span className="top-nav__brand">ZenForge Learning Studio</span>
        <div className="top-nav__spacer" />
        <div className="tab-pills" role="tablist" aria-label="学习模块">
          {TABS.map((t) => (
            <button
              key={t.key}
              type="button"
              role="tab"
              className="tab-pill"
              aria-selected={tab === t.key}
              onClick={() => setTab(t.key)}
            >
              {t.label}
            </button>
          ))}
        </div>
        <button
          type="button"
          className="tab-pill"
          aria-pressed={isDark}
          aria-label="切换主题"
          onClick={() => setTheme(isDark ? 'warm-cream' : 'obsidian')}
          style={{
            display: 'inline-flex',
            alignItems: 'center',
            gap: 6,
            border: '1px solid var(--border)',
            color: 'var(--text)',
          }}
        >
          {isDark ? <Sun size={14} /> : <Moon size={14} />}
          {isDark ? 'Obsidian Dark' : 'Warm Cream'}
        </button>
      </header>

      <main style={{ maxWidth: 1120, margin: '0 auto', padding: '24px 24px 64px' }}>
        {tab === 'arch' && <ArchFlowTab />}
        {tab === 'rustgo' && <RustGoTab />}
        {tab === 'compare' && <CompareTab />}
        {tab === 'study' && <StudyTab />}
      </main>
    </div>
  );
}
