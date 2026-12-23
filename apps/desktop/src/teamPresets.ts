export interface BlueprintRole {
  id: string;
  role: string;
  /** Tailored prompt template; any `{goal}` placeholder is replaced with the user's goal. */
  prompt: string;
  depends_on: string[];
  write_isolated: boolean;
  /** Short glyph for the pipeline preview. */
  icon: string;
}

export interface TeamBlueprint {
  id: string;
  name: string;
  /** Short label shown in the pipeline preview, e.g. `Architect → Backend ∥ Frontend`. */
  tagline: string;
  description: string;
  max_concurrency: number;
  roles: BlueprintRole[];
}

/** Shape accepted by `POST /teams/run` (kept local so this module stays DOM-free). */
export interface TeamTaskPayload {
  id: string;
  role: string;
  prompt: string;
  depends_on: string[];
  write_isolated: boolean;
}

const role = (
  icon: string,
  id: string,
  title: string,
  prompt: string,
  depends_on: string[] = [],
  write_isolated = false,
): BlueprintRole => ({
  id,
  role: title,
  prompt,
  depends_on,
  write_isolated,
  icon,
});

export const TEAM_BLUEPRINTS: TeamBlueprint[] = [
  {
    id: 'fullstack',
    name: 'Full-Stack Engineering Team',
    tagline: 'Architect → Backend ∥ Frontend → QA → Reviewer',
    description:
      'End-to-end feature delivery: design the contract, build backend and frontend in parallel, then verify and review.',
    max_concurrency: 3,
    roles: [
      role(
        '◇',
        'architect',
        'Architect & Researcher',
        'Goal: {goal}\n\nAs Architect & Researcher, analyze the requirements, inspect the existing codebase, and define the architecture, data model, and API contract. Identify files to change, risks, and clear acceptance criteria for the team. Do not edit code — deliver a concise implementation plan.',
      ),
      role(
        '⚙',
        'backend',
        'Backend Engineer',
        'Goal: {goal}\n\nImplement the backend portion: server logic, data models, API endpoints, and unit tests, following the architecture and API contract from the predecessor plan.',
        ['architect'],
        true,
      ),
      role(
        '◈',
        'frontend',
        'Frontend Engineer',
        'Goal: {goal}\n\nImplement the frontend portion: UI components, state wiring, API integration, and frontend tests, following the architecture and API contract from the predecessor plan.',
        ['architect'],
        true,
      ),
      role(
        '✓',
        'qa',
        'QA & Test Verifier',
        'Goal: {goal}\n\nRun the full test suites, verify cross-layer integration between the backend and frontend work, reproduce any failures, and report regressions or gaps concisely.',
        ['backend', 'frontend'],
      ),
      role(
        '★',
        'reviewer',
        'Code Reviewer',
        'Goal: {goal}\n\nPerform an independent code review of the delivered changes, check for security issues, edge cases, and maintainability problems, then produce the final ship summary with remaining risks.',
        ['qa'],
      ),
    ],
  },
  {
    id: 'swarm',
    name: 'Agent Swarm · Parallel Squad',
    tagline: 'Lead → 4 parallel workers → Verifier → Integrator',
    description:
      'Scale out with a parallel squad: the lead splits the goal into 4 independent tracks that run at once in isolated git worktrees.',
    max_concurrency: 5,
    roles: [
      role(
        '✦',
        'lead',
        'Swarm Orchestrator',
        'Goal: {goal}\n\nDecompose this goal into exactly 4 independent, parallel workstreams (Track 1–4) with clear boundaries, expected outputs, and no overlapping file ownership so the workers can run concurrently.',
      ),
      ...([1, 2, 3, 4] as const).map((n) =>
        role(
          '⚡',
          `worker-${n}`,
          `Track ${n} Implementation Agent`,
          `Goal: {goal}\n\nOwn Track ${n} of the plan from the Swarm Orchestrator. Work independently inside your isolated worktree, implement or research the assigned scope, and return a precise summary of changes, files touched, and verification performed.`,
          ['lead'],
          true,
        ),
      ),
      role(
        '✓',
        'verifier',
        'Cross-Verification QA',
        'Goal: {goal}\n\nCross-check the outputs of all 4 parallel tracks. Run tests, reconcile conflicting edits, and surface any gaps, overlaps, or integration conflicts in a clear report.',
        ['worker-1', 'worker-2', 'worker-3', 'worker-4'],
      ),
      role(
        '★',
        'integrator',
        'Release Integrator',
        'Goal: {goal}\n\nSynthesize the final deliverables from all tracks and the verification report into a cohesive result. Summarize what shipped, how it was verified, and any remaining follow-ups.',
        ['verifier'],
      ),
    ],
  },
  {
    id: 'research',
    name: 'Deep Research & Synthesis Squad',
    tagline: 'Web ∥ Code ∥ Benchmark → Editor',
    description:
      'Run three specialist analysts concurrently, then cross-verify their findings into a single structured report.',
    max_concurrency: 3,
    roles: [
      role(
        '◍',
        'web-researcher',
        'Web Researcher',
        'Goal: {goal}\n\nResearch the web for authoritative, up-to-date information on this goal. Gather primary sources, recent developments, and concrete facts with citations.',
      ),
      role(
        '⌘',
        'code-analyst',
        'Codebase & Technical Analyst',
        'Goal: {goal}\n\nAnalyze the local codebase and technical documentation relevant to this goal. Identify how existing systems work, constraints, and implementation details.',
      ),
      role(
        '⚖',
        'benchmarker',
        'Comparison & Trade-off Analyst',
        'Goal: {goal}\n\nCompare the relevant options, tools, or approaches for this goal. Evaluate trade-offs, benchmark data, costs, and risks in a structured matrix.',
      ),
      role(
        '★',
        'editor',
        'Lead Synthesizer',
        'Goal: {goal}\n\nCross-verify the findings from the web researcher, code analyst, and benchmarker. Resolve contradictions and produce one clear, structured report with key takeaways and recommendations.',
        ['web-researcher', 'code-analyst', 'benchmarker'],
      ),
    ],
  },
  {
    id: 'audit',
    name: 'Bug Hunt & Security Audit',
    tagline: 'Debugger ∥ Security → Fixer → Regression QA',
    description:
      'Diagnose root causes and audit security in parallel, apply a targeted fix in an isolated worktree, then verify no regressions.',
    max_concurrency: 2,
    roles: [
      role(
        '◎',
        'debugger',
        'Root-Cause Debugger',
        'Goal: {goal}\n\nReproduce the reported issue, trace the execution path, and identify the true root cause. Deliver evidence, the exact location of the defect, and a proposed fix.',
      ),
      role(
        '◈',
        'security',
        'Security Auditor',
        'Goal: {goal}\n\nAudit the relevant code path for security vulnerabilities and unsafe assumptions. Report concrete findings with severity, impact, and remediation guidance.',
      ),
      role(
        '⚙',
        'fixer',
        'Fix Engineer',
        'Goal: {goal}\n\nUsing the debugging and security findings, implement the minimal correct fix in your isolated worktree. Add or update tests that cover the defect and the security concern.',
        ['debugger', 'security'],
        true,
      ),
      role(
        '✓',
        'regression-qa',
        'Regression Tester',
        'Goal: {goal}\n\nVerify the applied fix: run the relevant test suites, check for regressions across the codebase, and confirm the security findings are resolved. Report pass/fail with evidence.',
        ['fixer'],
      ),
    ],
  },
];

export const DEFAULT_BLUEPRINT_ID = TEAM_BLUEPRINTS[0].id;

export function findBlueprint(id: string): TeamBlueprint {
  return TEAM_BLUEPRINTS.find((b) => b.id === id) ?? TEAM_BLUEPRINTS[0];
}

/** Fill a prompt template with the user's goal. Templates without `{goal}` still get the goal prefixed. */
export function interpolatePrompt(template: string, goal: string): string {
  const trimmed = goal.trim();
  if (!trimmed) return template.trim();
  if (template.includes('{goal}')) {
    return template.replaceAll('{goal}', trimmed).trim();
  }
  return `Goal: ${trimmed}\n\n${template.trim()}`;
}

/** Expand a blueprint against one goal into a `POST /teams/run` task list. */
export function buildBlueprintTasks(
  blueprint: TeamBlueprint,
  goal: string,
): TeamTaskPayload[] {
  return blueprint.roles.map((r) => ({
    id: r.id,
    role: r.role,
    prompt: interpolatePrompt(r.prompt, goal),
    depends_on: [...r.depends_on],
    write_isolated: r.write_isolated,
  }));
}

/** Returns one message per problem found; empty means the tasks form a valid DAG. */
export function validateTeamTasks(tasks: TeamTaskPayload[]): string[] {
  const issues: string[] = [];
  if (tasks.length < 2) issues.push('A team needs at least 2 tasks.');

  const seen = new Set<string>();
  for (const t of tasks) {
    if (!t.id.trim()) issues.push('Every task needs an id.');
    else if (seen.has(t.id)) issues.push(`Duplicate task id "${t.id}".`);
    seen.add(t.id);
    if (!t.role.trim()) issues.push(`Task "${t.id || '?'}" needs a role.`);
    if (!t.prompt.trim()) issues.push(`Task "${t.id || '?'}" needs a prompt.`);
  }

  for (const t of tasks) {
    for (const dep of t.depends_on) {
      if (dep === t.id) issues.push(`Task "${t.id}" cannot depend on itself.`);
      else if (!seen.has(dep)) issues.push(`Task "${t.id}" depends on unknown task "${dep}".`);
    }
  }

  const byId = new Map(tasks.map((t) => [t.id, t]));
  const state = new Map<string, 'visiting' | 'done'>();
  const visit = (id: string, stack: string[]): void => {
    const mark = state.get(id);
    if (mark === 'done') return;
    if (mark === 'visiting') {
      issues.push(`Dependency cycle: ${[...stack, id].join(' → ')}.`);
      return;
    }
    state.set(id, 'visiting');
    for (const dep of byId.get(id)?.depends_on ?? []) {
      if (byId.has(dep)) visit(dep, [...stack, id]);
    }
    state.set(id, 'done');
  };
  for (const t of byId.keys()) visit(t, []);

  return issues;
}

/** Topological levels: tasks with no unmet dependencies share a level and run in parallel. */
export function pipelineLevels(tasks: TeamTaskPayload[]): TeamTaskPayload[][] {
  const remaining = new Map(tasks.map((t) => [t.id, t]));
  const levels: TeamTaskPayload[][] = [];
  while (remaining.size > 0) {
    const ready = [...remaining.values()].filter((t) =>
      t.depends_on.every((d) => !remaining.has(d)),
    );
    if (ready.length === 0) break;
    levels.push(ready);
    for (const t of ready) remaining.delete(t.id);
  }
  return levels;
}

/** Human-readable label for a swarm hardware optimization profile. */
export function hardwareProfileLabel(profile?: string | null): string {
  switch ((profile ?? '').trim().toLowerCase()) {
    case 'apple_unified_metal':
      return 'Apple Unified · Metal';
    case 'nvidia_cuda_discrete':
      return 'NVIDIA CUDA · Discrete';
    case 'cpu_only':
      return 'CPU';
    default:
      return profile?.trim() ?? '';
  }
}

/** Human-readable label for a swarm coordination topology. */
export function topologyLabel(topology?: string | null): string {
  switch ((topology ?? '').trim().toLowerCase()) {
    case 'task_board':
      return 'TaskBoard';
    case 'orchestrator_dag':
    case 'dag':
      return 'DAG';
    case 'recursive_subagent':
    case 'recursive':
      return 'Recursive';
    default:
      return topology?.trim() ?? '';
  }
}

/** Cache hit percentage (0–100), or null when there is no input to measure. */
export function cacheHitPercent(
  totalInputTokens?: number | null,
  totalCachedTokens?: number | null,
  cacheHitRate?: number | null,
): number | null {
  if (!totalInputTokens || !Number.isFinite(totalInputTokens) || totalInputTokens <= 0) return null;
  const hasExplicitRate = typeof cacheHitRate === 'number' && Number.isFinite(cacheHitRate);
  const raw = hasExplicitRate
    ? (cacheHitRate as number)
    : Math.min(1, Math.max(0, (totalCachedTokens ?? 0) / totalInputTokens));
  // An explicit `cache_hit_rate` may be a 0–1 ratio or an already-scaled 0–100 percentage;
  // a derived ratio is always 0–1.
  const pct = hasExplicitRate && raw > 1 ? raw : raw * 100;
  return Math.round(Math.min(100, Math.max(0, pct)));
}

/** One board entry normalized across the wire shapes the server may emit. */
export interface BoardMessageView {
  sender: string;
  topic: string;
  content: string;
  ts?: string;
}

/** Normalizes `board_messages` entries, accepting either spec or Rust-native keys. */
export function boardMessageViews(rawMessages: unknown): BoardMessageView[] {
  if (!Array.isArray(rawMessages)) return [];
  const out: BoardMessageView[] = [];
  for (const raw of rawMessages) {
    if (!raw || typeof raw !== 'object') continue;
    const m = raw as Record<string, unknown>;
    const sender = String(m.sender ?? m.from ?? '').trim() || 'agent';
    const topic = String(m.topic ?? m.kind ?? m.to ?? '').trim() || 'message';
    const content = String(m.content ?? m.body ?? m.text ?? '').trim();
    const tsRaw = m.ts ?? m.created_at ?? m.timestamp;
    const ts = typeof tsRaw === 'string' && tsRaw.trim() ? tsRaw : undefined;
    if (!content && !sender) continue;
    out.push({ sender, topic, content, ...(ts ? { ts } : {}) });
  }
  return out;
}
