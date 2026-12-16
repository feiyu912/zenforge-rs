import { useEffect, useState } from 'react';
import { api, type TeamInfo } from '../api';

interface TaskDraft {
  id: string;
  role: string;
  prompt: string;
  depends_on: string;
  write_isolated: boolean;
}

interface TeamRunForm {
  team_id: string;
  max_concurrency: string;
  team_max_tokens: string;
}

const EMPTY_RUN_FORM: TeamRunForm = {
  team_id: '',
  max_concurrency: '2',
  team_max_tokens: '',
};

function newTask(index: number): TaskDraft {
  return {
    id: `task-${index + 1}`,
    role: '',
    prompt: '',
    depends_on: '',
    write_isolated: false,
  };
}

function statusColor(status: string): { color: string; background: string } {
  const s = status.toLowerCase();
  if (s === 'completed' || s === 'done' || s === 'success') {
    return { color: 'var(--accent)', background: 'var(--accent-soft)' };
  }
  if (s === 'failed' || s === 'error') {
    return {
      color: 'var(--diff-del-text)',
      background: 'var(--diff-del-bg)',
    };
  }
  if (s === 'running' || s === 'in_progress') {
    return { color: 'var(--accent)', background: 'var(--accent-soft)' };
  }
  return { color: 'var(--text-secondary)', background: 'var(--surface-active)' };
}

export function TeamsView() {
  const [teams, setTeams] = useState<TeamInfo[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [running, setRunning] = useState(false);

  const [runForm, setRunForm] = useState<TeamRunForm>(EMPTY_RUN_FORM);
  const [tasks, setTasks] = useState<TaskDraft[]>([newTask(0), newTask(1)]);

  const load = async () => {
    setError(null);
    try {
      const res = await api.teams();
      setTeams(res.teams ?? []);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  const setRunField = <K extends keyof TeamRunForm>(
    key: K,
    value: TeamRunForm[K]
  ) => setRunForm((prev) => ({ ...prev, [key]: value }));

  const updateTask = (index: number, patch: Partial<TaskDraft>) => {
    setTasks((prev) =>
      prev.map((t, i) => (i === index ? { ...t, ...patch } : t))
    );
  };

  const addTask = () => setTasks((prev) => [...prev, newTask(prev.length)]);

  const removeTask = (index: number) =>
    setTasks((prev) => (prev.length <= 2 ? prev : prev.filter((_, i) => i !== index)));

  const runTeam = async () => {
    const cleaned = tasks
      .map((t) => ({
        id: t.id.trim(),
        role: t.role.trim(),
        prompt: t.prompt.trim(),
        depends_on: t.depends_on
          .split(',')
          .map((d) => d.trim())
          .filter(Boolean),
        write_isolated: t.write_isolated,
      }))
      .filter((t) => t.id && t.role && t.prompt);

    if (cleaned.length < 2) {
      setError('Add at least 2 tasks with an id, role, and prompt.');
      return;
    }

    setRunning(true);
    setError(null);
    try {
      const maxConcurrency = Number(runForm.max_concurrency);
      const teamMaxTokens = Number(runForm.team_max_tokens);
      const result = await api.runTeam({
        team_id: runForm.team_id.trim() || undefined,
        max_concurrency:
          Number.isFinite(maxConcurrency) && maxConcurrency > 0
            ? maxConcurrency
            : undefined,
        team_max_tokens:
          Number.isFinite(teamMaxTokens) && teamMaxTokens > 0
            ? teamMaxTokens
            : undefined,
        tasks: cleaned,
      });
      setTeams((prev) => [result, ...prev]);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setRunning(false);
    }
  };

  return (
    <div className="zf-page">
      <div className="zf-page-inner">
        <h1 className="zf-page-title">Multi-Agent Teams</h1>
        <p className="zf-page-sub">
          Run a DAG of specialized agent tasks with dependencies and optional
          git worktree write isolation.
        </p>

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

        <div className="zf-card" style={{ padding: 16, marginBottom: 20 }}>
          <h2 style={{ fontSize: 14, fontWeight: 600, margin: '0 0 12px' }}>
            Run Team DAG
          </h2>

          <div
            style={{
              display: 'grid',
              gridTemplateColumns: 'repeat(3, minmax(0, 1fr))',
              gap: 12,
            }}
          >
            <div className="zf-field">
              <label>Team ID (optional)</label>
              <input
                value={runForm.team_id}
                onChange={(e) => setRunField('team_id', e.target.value)}
                placeholder="e.g. release-prep"
              />
            </div>
            <div className="zf-field">
              <label>Max Concurrency</label>
              <input
                type="number"
                value={runForm.max_concurrency}
                onChange={(e) => setRunField('max_concurrency', e.target.value)}
                placeholder="2"
              />
            </div>
            <div className="zf-field">
              <label>Team Max Tokens</label>
              <input
                type="number"
                value={runForm.team_max_tokens}
                onChange={(e) => setRunField('team_max_tokens', e.target.value)}
                placeholder="Unlimited"
              />
            </div>
          </div>

          <div
            style={{
              display: 'flex',
              flexDirection: 'column',
              gap: 10,
              marginBottom: 12,
            }}
          >
            {tasks.map((task, index) => (
              <div
                key={index}
                style={{
                  border: '1px solid var(--border-color)',
                  borderRadius: 10,
                  padding: 12,
                  background: 'var(--surface-bg)',
                }}
              >
                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    marginBottom: 8,
                  }}
                >
                  <span style={{ fontSize: 12.5, fontWeight: 600 }}>
                    Task {index + 1}
                  </span>
                  {tasks.length > 2 && (
                    <button
                      className="zf-btn"
                      onClick={() => removeTask(index)}
                    >
                      Remove
                    </button>
                  )}
                </div>
                <div
                  style={{
                    display: 'grid',
                    gridTemplateColumns: 'repeat(3, minmax(0, 1fr))',
                    gap: 10,
                  }}
                >
                  <div className="zf-field">
                    <label>Task ID</label>
                    <input
                      value={task.id}
                      onChange={(e) =>
                        updateTask(index, { id: e.target.value })
                      }
                      placeholder="research"
                    />
                  </div>
                  <div className="zf-field">
                    <label>Role</label>
                    <input
                      value={task.role}
                      onChange={(e) =>
                        updateTask(index, { role: e.target.value })
                      }
                      placeholder="researcher"
                    />
                  </div>
                  <div className="zf-field">
                    <label>Depends On (comma separated)</label>
                    <input
                      value={task.depends_on}
                      onChange={(e) =>
                        updateTask(index, { depends_on: e.target.value })
                      }
                      placeholder="task-1"
                    />
                  </div>
                </div>
                <div className="zf-field" style={{ marginBottom: 8 }}>
                  <label>Prompt</label>
                  <textarea
                    rows={2}
                    value={task.prompt}
                    onChange={(e) =>
                      updateTask(index, { prompt: e.target.value })
                    }
                    placeholder="What should this role accomplish?"
                  />
                </div>
                <label
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    gap: 8,
                    fontSize: 12.5,
                    color: 'var(--text-secondary)',
                  }}
                >
                  <input
                    type="checkbox"
                    checked={task.write_isolated}
                    onChange={(e) =>
                      updateTask(index, {
                        write_isolated: e.target.checked,
                      })
                    }
                  />
                  Write isolated (git worktree)
                </label>
              </div>
            ))}
          </div>

          <div style={{ display: 'flex', gap: 8 }}>
            <button className="zf-btn" onClick={addTask}>
              + Add Task
            </button>
            <button
              className="zf-btn primary"
              disabled={running}
              onClick={runTeam}
            >
              {running ? 'Running Team…' : 'Run Team DAG'}
            </button>
          </div>
        </div>

        <h2 style={{ fontSize: 14, fontWeight: 600, margin: '0 0 10px' }}>
          Team Runs ({teams.length})
        </h2>

        {loading ? (
          <p style={{ color: 'var(--text-secondary)' }}>Loading team runs…</p>
        ) : teams.length === 0 ? (
          <p style={{ color: 'var(--text-muted)' }}>
            No team runs yet. Compose a DAG above to get started.
          </p>
        ) : (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
            {teams.map((team, idx) => {
              const teamStatus = statusColor(team.status);
              return (
                <div className="zf-card" key={team.team_id || idx}>
                  <div
                    style={{
                      display: 'flex',
                      alignItems: 'center',
                      gap: 10,
                      padding: '10px 12px',
                      borderBottom: '1px solid var(--border-color)',
                      flexWrap: 'wrap',
                    }}
                  >
                    <span style={{ fontWeight: 600 }}>
                      {team.team_id || `Team run ${idx + 1}`}
                    </span>
                    <span
                      className="zf-card-status"
                      style={{
                        marginLeft: 0,
                        ...teamStatus,
                      }}
                    >
                      {team.status}
                    </span>
                    <span
                      style={{
                        fontSize: 11.5,
                        color: 'var(--text-muted)',
                      }}
                    >
                      {team.total_tokens} tokens
                    </span>
                    <span
                      style={{
                        fontSize: 11.5,
                        color: 'var(--text-muted)',
                        marginLeft: 'auto',
                      }}
                    >
                      {team.created_at}
                    </span>
                  </div>

                  {team.error && (
                    <div
                      style={{
                        padding: '8px 12px',
                        fontSize: 12.5,
                        color: 'var(--diff-del-text)',
                        background: 'var(--diff-del-bg)',
                        borderBottom: '1px solid var(--border-color)',
                      }}
                    >
                      {team.error}
                    </div>
                  )}

                  <div
                    style={{
                      padding: 12,
                      display: 'flex',
                      flexDirection: 'column',
                      gap: 8,
                    }}
                  >
                    {team.results.map((res) => {
                      const resStatus = statusColor(res.status);
                      return (
                        <div
                          key={res.task_id}
                          style={{
                            border: '1px solid var(--border-color)',
                            borderRadius: 10,
                            padding: 10,
                            background: 'var(--surface-bg)',
                          }}
                        >
                          <div
                            style={{
                              display: 'flex',
                              alignItems: 'center',
                              gap: 8,
                              flexWrap: 'wrap',
                            }}
                          >
                            <span style={{ fontWeight: 600, fontSize: 12.5 }}>
                              {res.task_id}
                            </span>
                            <span className="zf-ext-tag">{res.role}</span>
                            <span
                              className="zf-card-status"
                              style={{ marginLeft: 0, ...resStatus }}
                            >
                              {res.status}
                            </span>
                            <span
                              style={{
                                marginLeft: 'auto',
                                fontSize: 11,
                                color: 'var(--text-muted)',
                              }}
                            >
                              {res.tokens_used} tok · {res.duration_ms} ms
                            </span>
                          </div>
                          {res.summary && (
                            <div
                              style={{
                                fontSize: 12.5,
                                color: 'var(--text-secondary)',
                                marginTop: 6,
                                whiteSpace: 'pre-wrap',
                              }}
                            >
                              {res.summary}
                            </div>
                          )}
                          {res.error && (
                            <div
                              style={{
                                fontSize: 12.5,
                                color: 'var(--diff-del-text)',
                                marginTop: 6,
                                whiteSpace: 'pre-wrap',
                              }}
                            >
                              {res.error}
                            </div>
                          )}
                        </div>
                      );
                    })}
                    {team.results.length === 0 && (
                      <span style={{ color: 'var(--text-muted)', fontSize: 12.5 }}>
                        No task results.
                      </span>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
}

export default TeamsView;
