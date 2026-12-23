import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Check,
  ChevronDown,
  ChevronRight,
  Cpu,
  GitBranch,
  Layers,
  Play,
  Plus,
  RefreshCw,
  Rocket,
  SlidersHorizontal,
  X,
} from 'lucide-react';
import { api, type InfraStatus, type TeamInfo } from '../api';
import {
  DEFAULT_BLUEPRINT_ID,
  TEAM_BLUEPRINTS,
  boardMessageViews,
  buildBlueprintTasks,
  cacheHitPercent,
  findBlueprint,
  hardwareProfileLabel,
  interpolatePrompt,
  pipelineLevels,
  topologyLabel,
  validateTeamTasks,
  type BoardMessageView,
  type TeamBlueprint,
  type TeamTaskPayload,
} from '../teamPresets';

interface TaskDraft {
  id: string;
  role: string;
  prompt: string;
  depends_on: string;
  write_isolated: boolean;
  /** Raw prompt template from the blueprint; re-interpolated when the goal changes. */
  template: string;
}

interface RunSettings {
  team_id: string;
  max_concurrency: string;
  team_max_tokens: string;
}

interface HardwareHint {
  label: string;
  concurrency: number | null;
}

type Tone = 'ok' | 'running' | 'error' | 'idle';

function statusTone(status: string): Tone {
  const s = status.toLowerCase();
  if (s === 'completed' || s === 'succeeded' || s === 'done' || s === 'success') return 'ok';
  if (s === 'running' || s === 'in_progress' || s === 'queued' || s === 'pending') return 'running';
  if (s === 'failed' || s === 'error') return 'error';
  return 'idle';
}

function StatusPill({ status }: { status: string }) {
  const tone = statusTone(status);
  return (
    <span className={`zf-tm-pill ${tone}`}>
      <span className="zf-tm-pill-dot" aria-hidden="true" />
      {status || 'unknown'}
    </span>
  );
}

function formatDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return '0 ms';
  if (ms < 1000) return `${Math.round(ms)} ms`;
  const s = ms / 1000;
  if (s < 60) return `${s.toFixed(1)} s`;
  const m = Math.floor(s / 60);
  return `${m}m ${Math.round(s - m * 60)}s`;
}

function formatTimestamp(iso: string): string {
  if (!iso) return '';
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  const now = new Date();
  const sameYear = date.getFullYear() === now.getFullYear();
  const pad = (n: number) => String(n).padStart(2, '0');
  const hhmm = `${pad(date.getHours())}:${pad(date.getMinutes())}`;
  const datePart = sameYear
    ? `${pad(date.getMonth() + 1)}-${pad(date.getDate())}`
    : `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
  return `${datePart} ${hhmm}`;
}

function formatTokens(tokens: number): string {
  if (!Number.isFinite(tokens)) return '0';
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(1)}M`;
  if (tokens >= 10_000) return `${(tokens / 1000).toFixed(1)}k`;
  return String(tokens);
}

function iconForBlueprint(id: string, fallback: string): string {
  switch (id) {
    case 'fullstack':
      return '◈';
    case 'swarm':
      return '✦';
    case 'research':
      return '◍';
    case 'audit':
      return '◎';
    default:
      return fallback || '◈';
  }
}

function draftsFromBlueprint(blueprint: TeamBlueprint, goal: string): TaskDraft[] {
  return blueprint.roles.map((r) => ({
    id: r.id,
    role: r.role,
    prompt: interpolatePrompt(r.prompt, goal),
    depends_on: r.depends_on.join(', '),
    write_isolated: r.write_isolated,
    template: r.prompt,
  }));
}

function newTaskDraft(index: number): TaskDraft {
  return {
    id: `task-${index + 1}`,
    role: '',
    prompt: '',
    depends_on: '',
    write_isolated: false,
    template: '',
  };
}

function fallbackHardwareHint(status: InfraStatus | null): HardwareHint | null {
  if (!status) return null;
  const hw = status.hardware;
  const parts: string[] = [];
  if (hw?.cpu_cores) parts.push(`${hw.cpu_cores} CPU cores`);
  if (hw?.ram_total_mb) {
    const gb = Math.round(hw.ram_total_mb / 1024);
    if (gb > 0) parts.push(`${gb} GB RAM`);
  }
  const accel = hw?.accelerators?.[0]?.name;
  if (accel) parts.push(accel);
  const rec = Number.isFinite(status.recommended_swarm_concurrency)
    ? status.recommended_swarm_concurrency
    : null;
  if (parts.length === 0 && rec === null) return null;
  return {
    label: parts.join(' · ') || 'Local hardware',
    concurrency: rec,
  };
}

export function TeamsView() {
  const [teams, setTeams] = useState<TeamInfo[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [running, setRunning] = useState(false);
  const [hardware, setHardware] = useState<HardwareHint | null>(null);

  const [blueprintId, setBlueprintId] = useState<string>(DEFAULT_BLUEPRINT_ID);
  const [goal, setGoal] = useState('');
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [dirtyDag, setDirtyDag] = useState(false);

  const [teamId, setTeamId] = useState('');
  const [maxConcurrency, setMaxConcurrency] = useState('');
  const [teamMaxTokens, setTeamMaxTokens] = useState('');
  const [topology, setTopology] = useState<'auto' | 'task_board' | 'orchestrator_dag' | 'recursive_subagent'>('auto');
  const [tasks, setTasks] = useState<TaskDraft[]>(() =>
    draftsFromBlueprint(findBlueprint(DEFAULT_BLUEPRINT_ID), ''),
  );

  const activeBlueprint = useMemo(
    () => findBlueprint(blueprintId),
    [blueprintId],
  );
  const pollTimer = useRef<number | null>(null);
  const pollCount = useRef(0);

  const load = async (silent = false) => {
    if (silent) setRefreshing(true);
    else setLoading(true);
    setError(null);
    try {
      const res = await api.teams();
      setTeams(res.teams ?? []);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (silent) setRefreshing(false);
      else setLoading(false);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  useEffect(() => {
    let alive = true;
    const fetchHardware = async () => {
      const maybeApi = api as unknown as {
        infraHardware?: () => Promise<never>;
        infraStatus?: () => Promise<InfraStatus>;
      };
      try {
        if (typeof maybeApi.infraHardware === 'function') {
          // Best-effort compatibility with server builds exposing a dedicated endpoint.
          const raw = (await maybeApi.infraHardware()) as unknown as {
            recommended_swarm_concurrency?: number;
            cpu_cores?: number;
            ram_total_mb?: number;
            cpu_brand?: string;
            accelerators?: Array<{ name?: string }>;
          };
          if (alive && raw) {
            const parts: string[] = [];
            if (raw.cpu_brand) parts.push(raw.cpu_brand);
            if (raw.cpu_cores) parts.push(`${raw.cpu_cores} CPU cores`);
            if (raw.ram_total_mb) parts.push(`${Math.round(raw.ram_total_mb / 1024)} GB RAM`);
            setHardware({
              label: parts.join(' · ') || 'Local hardware',
              concurrency:
                typeof raw.recommended_swarm_concurrency === 'number'
                  ? raw.recommended_swarm_concurrency
                  : null,
            });
            return;
          }
        }
        if (typeof maybeApi.infraStatus === 'function') {
          const status = await maybeApi.infraStatus();
          if (!alive) return;
          const hint = fallbackHardwareHint(status);
          if (hint) setHardware(hint);
        }
      } catch {
        // Hardware hints are optional; leave silently empty.
      }
    };
    void fetchHardware();
    return () => {
      alive = false;
    };
  }, []);

  // Poll while any team run is still in-flight so the list stays live.
  useEffect(() => {
    const active = teams.some((t) => statusTone(t.status) === 'running');
    if (!active) {
      pollCount.current = 0;
      return;
    }
    if (pollCount.current >= 120) return;
    pollTimer.current = window.setTimeout(() => {
      pollCount.current += 1;
      void load(true);
    }, 2500);
    return () => {
      if (pollTimer.current) window.clearTimeout(pollTimer.current);
    };
  }, [teams]);

  const selectBlueprint = (id: string) => {
    const next = findBlueprint(id);
    setBlueprintId(next.id);
    setDirtyDag(false);
    setTasks(draftsFromBlueprint(next, goal));
    setMaxConcurrency('');
    setError(null);
  };

  // Re-interpolate untouched blueprint prompts as the goal changes.
  useEffect(() => {
    if (dirtyDag) return;
    setTasks(draftsFromBlueprint(activeBlueprint, goal));
  }, [goal, activeBlueprint, dirtyDag]);

  const updateTask = (index: number, patch: Partial<TaskDraft>) => {
    setDirtyDag(true);
    setTasks((prev) =>
      prev.map((t, i) => (i === index ? { ...t, ...patch } : t)),
    );
  };

  const addTask = () => {
    setDirtyDag(true);
    setTasks((prev) => [...prev, newTaskDraft(prev.length)]);
  };

  const removeTask = (index: number) => {
    setDirtyDag(true);
    setTasks((prev) =>
      prev.length <= 1 ? prev : prev.filter((_, i) => i !== index),
    );
  };

  const cleanDependents = (draft: TaskDraft): string[] =>
    draft.depends_on
      .split(',')
      .map((d) => d.trim())
      .filter(Boolean);

  const cleanedTasks: TeamTaskPayload[] = useMemo(
    () =>
      tasks
        .map((t) => ({
          id: t.id.trim(),
          role: t.role.trim(),
          prompt: t.prompt.trim(),
          depends_on: cleanDependents(t),
          write_isolated: t.write_isolated,
        }))
        .filter((t) => t.id && t.role),
    [tasks],
  );

  const dagIssues = useMemo(
    () => validateTeamTasks(cleanedTasks.filter((t) => t.prompt.trim().length > 0)),
    [cleanedTasks],
  );

  const goalReady = goal.trim().length > 0;
  const canLaunch = goalReady && !running;

  const launchTeam = async () => {
    if (!goal.trim()) {
      setError('Describe a team goal to launch your squad.');
      return;
    }
    const payloadTasks = dirtyDag
      ? cleanedTasks
      : buildBlueprintTasks(activeBlueprint, goal).map((t) => ({
          ...t,
          prompt: t.prompt.trim(),
        }));

    const issues = validateTeamTasks(payloadTasks);
    if (issues.length > 0) {
      setDrawerOpen(true);
      setError(issues[0]);
      return;
    }

    const concurrencyNum = Number(maxConcurrency);
    const maxTokensNum = Number(teamMaxTokens);
    const concurrency = Number.isFinite(concurrencyNum) && concurrencyNum > 0
      ? Math.min(8, Math.round(concurrencyNum))
      : activeBlueprint.max_concurrency;

    setRunning(true);
    setError(null);
    try {
      const result = await api.runTeam({
        team_id: teamId.trim() || undefined,
        max_concurrency: concurrency,
        team_max_tokens:
          Number.isFinite(maxTokensNum) && maxTokensNum > 0
            ? Math.round(maxTokensNum)
            : undefined,
        ...(topology !== 'auto' ? { topology } : {}),
        tasks: payloadTasks,
      });
      setTeams((prev) => [result, ...prev]);
      pollCount.current = 0;
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setRunning(false);
    }
  };

  const previewLevels = useMemo(
    () => pipelineLevels(buildBlueprintTasks(activeBlueprint, '__preview__')),
    [activeBlueprint],
  );

  const customLevels = useMemo(
    () => pipelineLevels(cleanedTasks.filter((t) => t.id && t.role)),
    [cleanedTasks],
  );

  const effectiveConcurrency =
    Number(maxConcurrency) > 0
      ? Math.min(8, Math.round(Number(maxConcurrency)))
      : activeBlueprint.max_concurrency;

  const suggestedConcurrency = hardware?.concurrency ?? null;
  const concurrencyOverSuggestion =
    suggestedConcurrency !== null && effectiveConcurrency > suggestedConcurrency;

  return (
    <div className="zf-page zf-tm-page">
      <div className="zf-page-inner zf-tm-inner">
        <header className="zf-tm-header">
          <div className="zf-tm-header-copy">
            <h1 className="zf-page-title">Agent Teams</h1>
            <p className="zf-page-sub">
              Pick a ready-to-run squad, describe the outcome you want, and let
              specialized agents execute a dependency-aware DAG in parallel.
            </p>
          </div>
          <div className="zf-tm-hardware" aria-live="polite">
            <Cpu size={14} strokeWidth={2.2} />
            {hardware ? (
              <span>
                {hardware.label}
                {hardware.concurrency !== null && (
                  <span className="zf-tm-hardware-rec">
                    · ~{hardware.concurrency} parallel agents recommended
                  </span>
                )}
              </span>
            ) : (
              <span className="zf-tm-hardware-muted">
                Hardware-scaled concurrency when available
              </span>
            )}
          </div>
        </header>

        {error && (
          <div className="zf-tm-alert" role="alert">
            <span>{error}</span>
            <button
              type="button"
              className="zf-tm-alert-close"
              onClick={() => setError(null)}
              aria-label="Dismiss error"
            >
              <X size={14} />
            </button>
          </div>
        )}

        <section className="zf-tm-section">
          <div className="zf-tm-section-head">
            <h2 className="zf-tm-section-title">Choose a team blueprint</h2>
            <span className="zf-tm-section-hint">
              {TEAM_BLUEPRINTS.length} ready-made squads · click to preview
            </span>
          </div>
          <div className="zf-tm-blueprints" role="radiogroup" aria-label="Team blueprints">
            {TEAM_BLUEPRINTS.map((bp) => {
              const active = bp.id === blueprintId;
              return (
                <button
                  key={bp.id}
                  type="button"
                  role="radio"
                  aria-checked={active}
                  aria-label={`${bp.name}: ${bp.description}`}
                  className={`zf-tm-blueprint${active ? ' active' : ''}`}
                  onClick={() => selectBlueprint(bp.id)}
                >
                  <div className="zf-tm-blueprint-top">
                    <span className="zf-tm-blueprint-icon">
                      {iconForBlueprint(bp.id, bp.roles[0]?.icon)}
                    </span>
                    <span className="zf-tm-blueprint-name">{bp.name}</span>
                    {active && (
                      <span className="zf-tm-blueprint-check" aria-hidden="true">
                        <Check size={12} strokeWidth={2.6} />
                      </span>
                    )}
                  </div>
                  <p className="zf-tm-blueprint-desc">{bp.description}</p>
                  <div className="zf-tm-badges">
                    <span className="zf-tm-badge">
                      <Layers size={11} />
                      {bp.roles.length} agents
                    </span>
                    <span className="zf-tm-badge">
                      <Cpu size={11} />
                      {bp.max_concurrency} at once
                    </span>
                  </div>
                  <div className="zf-tm-blueprint-pipeline" aria-hidden="true">
                    {bp.tagline}
                  </div>
                </button>
              );
            })}
          </div>
        </section>

        <section className="zf-tm-launch">
          <div className="zf-tm-launch-head">
            <div className="zf-tm-launch-title-wrap">
              <span className="zf-tm-launch-icon">{iconForBlueprint(activeBlueprint.id, '◈')}</span>
              <div className="zf-tm-launch-titles">
                <h2 className="zf-tm-launch-title">{activeBlueprint.name}</h2>
                <span className="zf-tm-launch-sub">{activeBlueprint.tagline}</span>
              </div>
            </div>
            <div className="zf-tm-pipeline">
              {previewLevels.map((level, li) => (
                <span key={li} className="zf-tm-pipeline-group">
                  {li > 0 && <span className="zf-tm-pipeline-arrow" aria-hidden="true">→</span>}
                  {level.map((task, ti) => {
                    const src = activeBlueprint.roles.find((r) => r.id === task.id);
                    return (
                      <span key={task.id} className="zf-tm-pipeline-node" title={task.role}>
                        {ti > 0 && <span className="zf-tm-pipeline-par" aria-hidden="true">∥</span>}
                        <span className="zf-tm-pipeline-glyph" aria-hidden="true">
                          {src?.icon ?? '•'}
                        </span>
                        <span className="zf-tm-pipeline-label">{src?.role ?? task.role}</span>
                      </span>
                    );
                  })}
                </span>
              ))}
            </div>
          </div>

          <label className="zf-tm-goal-label" htmlFor="zf-team-goal">
            Team Goal
          </label>
          <textarea
            id="zf-team-goal"
            className="zf-tm-goal"
            value={goal}
            onChange={(e) => setGoal(e.target.value)}
            placeholder="Describe what you want this team to build, debug, or research..."
            rows={4}
            onKeyDown={(e) => {
              if ((e.metaKey || e.ctrlKey) && e.key === 'Enter' && canLaunch) {
                e.preventDefault();
                void launchTeam();
              }
            }}
          />

          <div className="zf-tm-launch-actions">
            <div className="zf-tm-launch-meta">
              <span className="zf-tm-meta-chip">
                <Layers size={12} />
                {activeBlueprint.roles.length} roles
              </span>
              <span className={`zf-tm-meta-chip${concurrencyOverSuggestion ? ' warn' : ''}`}>
                <Cpu size={12} />
                concurrency {effectiveConcurrency}
                {suggestedConcurrency !== null && concurrencyOverSuggestion
                  ? ` · recommended ≤ ${suggestedConcurrency}`
                  : ''}
              </span>
              <label className="zf-tm-meta-chip" title="Coordination topology">
                <Layers size={12} />
                <select
                  aria-label="Coordination topology"
                  value={topology}
                  onChange={(e) =>
                    setTopology(
                      e.target.value as
                        | 'auto'
                        | 'task_board'
                        | 'orchestrator_dag'
                        | 'recursive_subagent',
                    )
                  }
                  style={{
                    background: 'transparent',
                    border: 'none',
                    color: 'inherit',
                    fontSize: 'inherit',
                    fontFamily: 'inherit',
                    outline: 'none',
                    cursor: 'pointer',
                  }}
                >
                  <option value="auto">Auto</option>
                  <option value="task_board">TaskBoard</option>
                  <option value="orchestrator_dag">DAG</option>
                  <option value="recursive_subagent">Recursive</option>
                </select>
              </label>
              <span className="zf-tm-meta-hint">⌘/Ctrl + Enter to launch</span>
            </div>
            <button
              type="button"
              className="zf-tm-launch-btn"
              disabled={!canLaunch}
              onClick={() => void launchTeam()}
            >
              {running ? (
                <>
                  <RefreshCw size={15} className="zf-tm-spin" />
                  Launching…
                </>
              ) : (
                <>
                  <Rocket size={15} />
                  Launch Team
                </>
              )}
            </button>
          </div>
        </section>

        <section className="zf-tm-drawer">
          <button
            type="button"
            className="zf-tm-drawer-toggle"
            aria-expanded={drawerOpen}
            onClick={() => setDrawerOpen((v) => !v)}
          >
            <span className="zf-tm-drawer-toggle-icon">
              {drawerOpen ? <ChevronDown size={15} /> : <ChevronRight size={15} />}
            </span>
            <SlidersHorizontal size={14} />
            <span className="zf-tm-drawer-toggle-label">Customize Roles &amp; DAG</span>
            <span className="zf-tm-drawer-toggle-meta">
              {tasks.length} tasks · {effectiveConcurrency} parallel
            </span>
          </button>

          {drawerOpen && (
            <div className="zf-tm-drawer-body">
              <div className="zf-tm-drawer-grid">
                <div className="zf-field">
                  <label htmlFor="zf-team-id">Team ID (optional)</label>
                  <input
                    id="zf-team-id"
                    value={teamId}
                    onChange={(e) => setTeamId(e.target.value)}
                    placeholder="e.g. release-prep"
                  />
                </div>
                <div className="zf-field">
                  <label htmlFor="zf-team-concurrency">Max Concurrency (1–8)</label>
                  <input
                    id="zf-team-concurrency"
                    type="number"
                    min={1}
                    max={8}
                    value={maxConcurrency}
                    onChange={(e) => setMaxConcurrency(e.target.value)}
                    placeholder={String(activeBlueprint.max_concurrency)}
                  />
                </div>
                <div className="zf-field">
                  <label htmlFor="zf-team-tokens">Max Tokens (optional)</label>
                  <input
                    id="zf-team-tokens"
                    type="number"
                    min={0}
                    value={teamMaxTokens}
                    onChange={(e) => setTeamMaxTokens(e.target.value)}
                    placeholder="Unlimited"
                  />
                </div>
              </div>

              <div className="zf-tm-dag-bar">
                <span className="zf-tm-dag-bar-title">Dependency map</span>
                {customLevels.length > 0 ? (
                  <div className="zf-tm-pipeline zf-tm-pipeline-compact">
                    {customLevels.map((level, li) => (
                      <span key={li} className="zf-tm-pipeline-group">
                        {li > 0 && <span className="zf-tm-pipeline-arrow" aria-hidden="true">→</span>}
                        {level.map((task, ti) => (
                          <span key={`${task.id}-${ti}`} className="zf-tm-pipeline-node" title={`${task.id}: ${task.role}`}>
                            {ti > 0 && <span className="zf-tm-pipeline-par" aria-hidden="true">∥</span>}
                            <span className="zf-tm-pipeline-label">{task.role || task.id || 'task'}</span>
                          </span>
                        ))}
                      </span>
                    ))}
                  </div>
                ) : (
                  <span className="zf-tm-dag-empty">Add id + role + prompt to tasks to render the DAG.</span>
                )}
              </div>

              {customLevels.length > 0 && dagIssues.length > 0 && (
                <div className="zf-tm-alert subtle" role="status">
                  <span>{dagIssues[0]}</span>
                </div>
              )}

              <div className="zf-tm-task-list">
                {tasks.map((task, index) => (
                  <div key={index} className="zf-tm-task">
                    <div className="zf-tm-task-head">
                      <span className="zf-tm-task-index">Task {index + 1}</span>
                      {task.write_isolated && (
                        <span className="zf-tm-badge soft">
                          <GitBranch size={11} />
                          isolated worktree
                        </span>
                      )}
                      {tasks.length > 1 && (
                        <button
                          type="button"
                          className="zf-tm-task-remove"
                          onClick={() => removeTask(index)}
                          aria-label={`Remove task ${index + 1}`}
                        >
                          <X size={13} />
                          Remove
                        </button>
                      )}
                    </div>
                    <div className="zf-tm-task-grid">
                      <div className="zf-field">
                        <label>Task ID</label>
                        <input
                          value={task.id}
                          onChange={(e) => updateTask(index, { id: e.target.value })}
                          placeholder="research"
                        />
                      </div>
                      <div className="zf-field">
                        <label>Role</label>
                        <input
                          value={task.role}
                          onChange={(e) => updateTask(index, { role: e.target.value })}
                          placeholder="researcher"
                        />
                      </div>
                      <div className="zf-field">
                        <label>Depends On</label>
                        <input
                          value={task.depends_on}
                          onChange={(e) => updateTask(index, { depends_on: e.target.value })}
                          placeholder="comma separated, e.g. architect, qa"
                        />
                      </div>
                    </div>
                    <div className="zf-field zf-tm-task-prompt">
                      <label>Prompt</label>
                      <textarea
                        rows={3}
                        value={task.prompt}
                        onChange={(e) =>
                          updateTask(index, { prompt: e.target.value, template: '' })
                        }
                        placeholder="What should this role accomplish?"
                      />
                    </div>
                    <label className="zf-tm-check">
                      <input
                        type="checkbox"
                        checked={task.write_isolated}
                        onChange={(e) =>
                          updateTask(index, { write_isolated: e.target.checked })
                        }
                      />
                      Write isolated (git worktree)
                    </label>
                  </div>
                ))}
              </div>

              <div className="zf-tm-task-actions">
                <button type="button" className="zf-btn" onClick={addTask}>
                  <Plus size={14} /> Add Role
                </button>
                <button
                  type="button"
                  className="zf-btn"
                  onClick={() => {
                    setDirtyDag(false);
                    setTasks(draftsFromBlueprint(activeBlueprint, goal));
                    setError(null);
                  }}
                >
                  Reset to blueprint
                </button>
              </div>
            </div>
          )}
        </section>

        <section className="zf-tm-runs">
          <div className="zf-tm-section-head">
            <h2 className="zf-tm-section-title">Active &amp; Recent Runs</h2>
            <span className="zf-tm-section-count">{teams.length}</span>
            <button
              type="button"
              className="zf-tm-refresh"
              onClick={() => void load(true)}
              disabled={loading || refreshing}
            >
              <RefreshCw size={13} className={refreshing ? 'zf-tm-spin' : ''} />
              Refresh
            </button>
          </div>

          {loading ? (
            <div className="zf-tm-empty">Loading team runs…</div>
          ) : teams.length === 0 ? (
            <div className="zf-tm-empty">
              <Play size={16} />
              No team runs yet. Pick a blueprint, describe a goal, and launch your
              first squad.
            </div>
          ) : (
            <div className="zf-tm-run-list">
              {teams.map((team, idx) => (
                <RunCard key={`${team.team_id}-${team.created_at}-${idx}`} team={team} index={idx} />
              ))}
            </div>
          )}
        </section>
      </div>
    </div>
  );
}

function RunCard({ team, index }: { team: TeamInfo; index: number }) {
  const [open, setOpen] = useState(true);
  const [boardOpen, setBoardOpen] = useState(false);
  const tone = statusTone(team.status);
  const taskCount = team.results.length;
  const doneCount = team.results.filter((r) => statusTone(r.status) === 'ok').length;
  const activeCount = team.results.filter((r) => statusTone(r.status) === 'running').length;

  const hwLabel = hardwareProfileLabel(team.optimization_profile);
  const topoLabel = topologyLabel(team.topology);
  const infraCap =
    typeof team.infra_concurrency_cap === 'number' && Number.isFinite(team.infra_concurrency_cap)
      ? team.infra_concurrency_cap
      : null;
  const cachePct = cacheHitPercent(
    team.total_input_tokens,
    team.total_cached_tokens,
    team.cache_hit_rate,
  );
  const showTelemetry = Boolean(hwLabel || topoLabel || infraCap !== null);
  const boardMessages: BoardMessageView[] = boardMessageViews(team.board_messages);

  return (
    <div className={`zf-tm-run ${tone}`}>
      <button
        type="button"
        className="zf-tm-run-head"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
      >
        <span className="zf-tm-run-chevron">
          {open ? <ChevronDown size={15} /> : <ChevronRight size={15} />}
        </span>
        <span className="zf-tm-run-id">{team.team_id || `Team run ${index + 1}`}</span>
        <StatusPill status={team.status} />
        <span className="zf-tm-run-progress">
          {doneCount}/{taskCount} done
          {activeCount > 0 ? ` · ${activeCount} running` : ''}
        </span>
        <span className="zf-tm-run-meta">
          {formatTokens(team.total_tokens)} tokens
        </span>
        <span className="zf-tm-run-time" title={team.created_at}>
          {formatTimestamp(team.created_at)}
        </span>
      </button>

      {showTelemetry && (
        <div className="zf-tm-telemetry">
          {hwLabel && (
            <span className="zf-tm-tel-pill hw" title="Hardware optimization profile">
              <Cpu size={12} />
              {hwLabel}
            </span>
          )}
          {topoLabel && (
            <span className="zf-tm-tel-pill topo" title="Coordination topology">
              <Layers size={12} />
              {topoLabel}
            </span>
          )}
          {infraCap !== null && (
            <span className="zf-tm-tel-pill cap" title="Infra concurrency cap">
              <SlidersHorizontal size={12} />
              Infra cap: {infraCap}
            </span>
          )}
          {cachePct !== null && (
            <span className="zf-tm-tel-pill cache" title="Prompt cache hit rate">
              Cache {cachePct}%
            </span>
          )}
        </div>
      )}

      {team.error && (
        <div className="zf-tm-run-error" role="status">
          {team.error}
        </div>
      )}

      {open && (
        <div className="zf-tm-run-body">
          {team.results.length === 0 && (
            <span className="zf-tm-run-empty">No task results yet.</span>
          )}
          {team.results.map((res) => (
            <div key={res.task_id} className={`zf-tm-task-result ${statusTone(res.status)}`}>
              <div className="zf-tm-task-result-head">
                <span className="zf-tm-task-result-id">{res.task_id}</span>
                <span className="zf-tm-role-tag">{res.role}</span>
                <StatusPill status={res.status} />
                <span className="zf-tm-task-result-meta">
                  {formatTokens(res.tokens_used)} tok · {formatDuration(res.duration_ms)}
                </span>
              </div>
              {res.summary && (
                <div className="zf-tm-task-result-summary">{res.summary}</div>
              )}
              {res.error && (
                <div className="zf-tm-task-result-error">{res.error}</div>
              )}
            </div>
          ))}
        </div>
      )}

      {boardMessages.length > 0 && (
        <div className="zf-tm-board">
          <button
            type="button"
            className="zf-tm-board-toggle"
            aria-expanded={boardOpen}
            onClick={() => setBoardOpen((v) => !v)}
          >
            <span className="zf-tm-run-chevron">
              {boardOpen ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
            </span>
            Peer Collaboration Board ({boardMessages.length} messages)
          </button>
          {boardOpen && (
            <div className="zf-tm-board-list">
              {boardMessages.map((msg, i) => (
                <div key={i} className="zf-tm-board-msg">
                  <div className="zf-tm-board-msg-head">
                    <span className="zf-tm-board-sender">{msg.sender}</span>
                    <span className="zf-tm-board-topic">{msg.topic}</span>
                    {msg.ts && (
                      <span className="zf-tm-board-ts">{formatTimestamp(msg.ts)}</span>
                    )}
                  </div>
                  {msg.content && (
                    <div className="zf-tm-board-content">{msg.content}</div>
                  )}
                </div>
              ))}
            </div>
          )}
        </div>
      )}
    </div>
  );
}

export default TeamsView;
