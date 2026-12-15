import { useEffect, useMemo, useState } from 'react';
import {
  COMPARISON_ROWS,
  ROADMAP_ITEMS,
  STUDY_DAYS,
  type ComparisonRow,
  type RoadmapItem,
} from '../data/content';

type CompareFilter = 'all' | ComparisonRow['status'];

const STORAGE_KEY = 'zf_learn_days';

const FILTER_LABELS: Record<CompareFilter, string> = {
  all: '全部',
  lead: '领先',
  parity: '持平',
  gap: '差距',
};

const PRIORITIES: RoadmapItem['priority'][] = ['P0', 'P1', 'P2'];

function readStoredDays(): number[] {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter((d): d is number => typeof d === 'number') : [];
  } catch {
    return [];
  }
}

export function CompareTab() {
  const [filter, setFilter] = useState<CompareFilter>('all');
  const rows = useMemo(
    () => (filter === 'all' ? COMPARISON_ROWS : COMPARISON_ROWS.filter((r) => r.status === filter)),
    [filter],
  );

  return (
    <div>
      <div className="tab-pills">
        {(Object.keys(FILTER_LABELS) as CompareFilter[]).map((f) => (
          <button
            key={f}
            type="button"
            className={`tab-pill${filter === f ? ' is-active' : ''}`}
            onClick={() => setFilter(f)}
          >
            {FILTER_LABELS[f]}
          </button>
        ))}
      </div>

      <table className="compare-table">
        <thead>
          <tr>
            <th>维度</th>
            <th>zenforge-rs</th>
            <th>Go 原版</th>
            <th>Codex CLI</th>
            <th>DSH</th>
          </tr>
        </thead>
        <tbody>
          {rows.map((r) => (
            <tr key={r.dim}>
              <td>
                <div>{r.dim}</div>
                <div className="score-bar">
                  <div className="score-bar__track">
                    <div className="score-bar__fill" style={{ width: `${r.score * 10}%` }} />
                  </div>
                  <span>{r.score}/10</span>
                </div>
              </td>
              <td>{r.zenforge}</td>
              <td>{r.goOrig}</td>
              <td>{r.codex}</td>
              <td>{r.dsh}</td>
            </tr>
          ))}
        </tbody>
      </table>

      <div className="roadmap">
        {PRIORITIES.map((p) => (
          <div key={p} className="roadmap-group">
            <h4>{p}</h4>
            <div className="day-grid">
              {ROADMAP_ITEMS.filter((item) => item.priority === p).map((item) => (
                <div key={item.title} className="day-card">
                  <div className="arch-node__title">
                    <span className="badge badge--p">{item.priority}</span> {item.title}
                  </div>
                  <p>{item.desc}</p>
                  <div className="arch-node__meta">指标：{item.metric}</div>
                </div>
              ))}
            </div>
          </div>
        ))}
      </div>
    </div>
  );
}

export function StudyTab() {
  const [doneDays, setDoneDays] = useState<number[]>(readStoredDays);

  useEffect(() => {
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(doneDays));
    } catch {
      // 存储不可用时仅保留内存状态
    }
  }, [doneDays]);

  const toggleDay = (day: number) => {
    setDoneDays((prev) => (prev.includes(day) ? prev.filter((d) => d !== day) : [...prev, day]));
  };

  const doneCount = STUDY_DAYS.filter((d) => doneDays.includes(d.day)).length;

  return (
    <div>
      <div className="progress">
        <div className="progress__fill" style={{ width: `${(doneCount / STUDY_DAYS.length) * 100}%` }} />
        <span>
          {doneCount} / {STUDY_DAYS.length} Days
        </span>
      </div>

      <div className="checklist">
        {STUDY_DAYS.map((d) => {
          const done = doneDays.includes(d.day);
          return (
            <div
              key={d.day}
              className={`day-card${done ? ' is-done' : ''}`}
              onClick={() => toggleDay(d.day)}
            >
              <input type="checkbox" checked={done} onChange={() => toggleDay(d.day)} onClick={(e) => e.stopPropagation()} />
              <div className="arch-node__title">
                Day {d.day} · {d.title}
              </div>
              <p>{d.goal}</p>
              <ul>
                {d.files.map((f) => (
                  <li key={f}>
                    <code>{f}</code>
                  </li>
                ))}
              </ul>
              <div className="arch-node__meta">
                <span className="badge">focus: {d.focus}</span>
                <span className="badge">skip: {d.skip}</span>
              </div>
            </div>
          );
        })}
      </div>
    </div>
  );
}
