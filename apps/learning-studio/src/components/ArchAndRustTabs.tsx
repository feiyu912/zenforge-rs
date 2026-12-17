import { useEffect, useState } from 'react';
import { Pause, Play, SkipForward, RotateCcw } from 'lucide-react';
import {
  ARCH_NODES,
  MESSAGE_FLOW_STEPS,
  RUST_GO_TOPICS,
  PITFALLS,
  type ArchNode,
} from '../data/content';

const LAYERS: ArchNode['layer'][] = ['UI', 'Server', 'Runtime', 'Core'];

export function ArchFlowTab() {
  const [selectedId, setSelectedId] = useState(ARCH_NODES[0].id);
  const [stepIdx, setStepIdx] = useState(0);
  const [playing, setPlaying] = useState(false);

  const selected = ARCH_NODES.find((n) => n.id === selectedId) ?? ARCH_NODES[0];
  const activeStep = MESSAGE_FLOW_STEPS[stepIdx];
  const flowNodeId = playing ? activeStep.nodeId : selected.id;

  useEffect(() => {
    if (!playing) return;
    const timer = window.setInterval(() => {
      setStepIdx((i) => (i + 1) % MESSAGE_FLOW_STEPS.length);
    }, 1200);
    return () => window.clearInterval(timer);
  }, [playing]);

  return (
    <div style={{ display: 'grid', gap: 20 }}>
      <section aria-label="架构节点">
        <div className="arch-grid" role="group" aria-label="架构节点">
          {ARCH_NODES.map((n) => (
            <button
              key={n.id}
              type="button"
              className={`arch-node${n.id === flowNodeId ? ' is-active' : ''}`}
              aria-pressed={n.id === selected.id}
              onClick={() => setSelectedId(n.id)}
            >
              <span className="arch-node__title">{n.name}</span>
              <span className="arch-node__meta">
                {n.layer} · 依赖 {n.deps.length} 项
              </span>
            </button>
          ))}
        </div>
      </section>

      <aside
        aria-label="节点详情"
        style={{
          display: 'grid',
          gap: 8,
          padding: 16,
          border: '1px solid var(--border)',
          borderRadius: 12,
          background: 'var(--bg-elevated)',
        }}
      >
        <strong>{selected.name}</strong>
        <span className="arch-node__meta">{selected.summary}</span>
        <div className="arch-node__meta">图层：{selected.layer}</div>
        <div className="arch-node__meta">文件：{selected.files.join('，')}</div>
        <div className="arch-node__meta">关键类型：{selected.keyTypes.join(' / ')}</div>
        <div className="arch-node__meta">
          依赖：{selected.deps.length ? selected.deps.join('，') : '无'}
        </div>
      </aside>

      <section aria-label="消息流模拟器" style={{ display: 'grid', gap: 10 }}>
        <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 8 }}>
          <button
            type="button"
            className="tab-pill"
            aria-pressed={playing}
            onClick={() => setPlaying((p) => !p)}
            style={{ display: 'inline-flex', alignItems: 'center', gap: 4, border: '1px solid var(--border)' }}
          >
            {playing ? <Pause size={14} /> : <Play size={14} />}
            {playing ? '暂停' : '播放'}
          </button>
          <button
            type="button"
            className="tab-pill"
            onClick={() => {
              setPlaying(false);
              setStepIdx((i) => (i + 1) % MESSAGE_FLOW_STEPS.length);
            }}
            style={{ display: 'inline-flex', alignItems: 'center', gap: 4, border: '1px solid var(--border)' }}
          >
            <SkipForward size={14} /> 下一步
          </button>
          <button
            type="button"
            className="tab-pill"
            onClick={() => {
              setPlaying(false);
              setStepIdx(0);
            }}
            style={{ display: 'inline-flex', alignItems: 'center', gap: 4, border: '1px solid var(--border)' }}
          >
            <RotateCcw size={14} /> 重置
          </button>
          <span className="arch-node__meta">
            步骤 {stepIdx + 1} / {MESSAGE_FLOW_STEPS.length}
          </span>
        </div>
        <div style={{ display: 'grid', gap: 8 }}>
          {MESSAGE_FLOW_STEPS.map((s, i) => (
            <button
              key={s.step}
              type="button"
              className={`flow-step${i === stepIdx ? ' is-active' : ''}`}
              aria-pressed={i === stepIdx}
              onClick={() => {
                setPlaying(false);
                setStepIdx(i);
              }}
              style={{ textAlign: 'left', font: 'inherit', color: 'var(--text)', cursor: 'pointer' }}
            >
              <strong>
                {s.step}. {s.title}
              </strong>
              <div className="arch-node__meta">
                {s.file} · {s.detail}
              </div>
            </button>
          ))}
        </div>
      </section>
    </div>
  );
}

export function RustGoTab() {
  const [topicId, setTopicId] = useState(RUST_GO_TOPICS[0].id);
  const topic = RUST_GO_TOPICS.find((t) => t.id === topicId) ?? RUST_GO_TOPICS[0];

  return (
    <div style={{ display: 'grid', gap: 20 }}>
      <div className="tab-pills" role="tablist" aria-label="Rust / Go 主题">
        {RUST_GO_TOPICS.map((t) => (
          <button
            key={t.id}
            type="button"
            role="tab"
            className="tab-pill"
            aria-selected={t.id === topic.id}
            onClick={() => setTopicId(t.id)}
          >
            {t.title}
          </button>
        ))}
      </div>

      <div className="code-compare">
        <div className="code-panel">
          <div className="code-panel__label">Rust</div>
          <pre>
            <code>{topic.rustCode}</code>
          </pre>
        </div>
        <div className="code-panel">
          <div className="code-panel__label">Go</div>
          <pre>
            <code>{topic.goCode}</code>
          </pre>
        </div>
      </div>

      <div
        role="note"
        style={{
          padding: 12,
          borderLeft: '3px solid var(--accent)',
          background: 'var(--accent-soft)',
          borderRadius: 8,
          color: 'var(--text)',
        }}
      >
        {topic.why}
      </div>

      <section aria-label="常见陷阱" style={{ display: 'grid', gap: 10 }}>
        <strong>常见陷阱</strong>
        <div className="arch-grid">
          {PITFALLS.map((p) => (
            <div
              key={p.title}
              className="arch-node"
              style={{ cursor: 'default', transform: 'none' }}
            >
              <span className="arch-node__title">{p.title}</span>
              <span className="arch-node__meta">{p.tip}</span>
            </div>
          ))}
        </div>
      </section>
    </div>
  );
}
