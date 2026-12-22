import test from 'node:test';
import assert from 'node:assert/strict';
import {
  DEFAULT_BLUEPRINT_ID,
  TEAM_BLUEPRINTS,
  buildBlueprintTasks,
  findBlueprint,
  interpolatePrompt,
  pipelineLevels,
  validateTeamTasks,
} from './teamPresets.ts';

test('there are 4 built-in blueprints with distinct ids and valid concurrency', () => {
  assert.equal(TEAM_BLUEPRINTS.length, 4);
  assert.equal(new Set(TEAM_BLUEPRINTS.map((b) => b.id)).size, 4);
  assert.equal(TEAM_BLUEPRINTS[0].id, DEFAULT_BLUEPRINT_ID);
  for (const blueprint of TEAM_BLUEPRINTS) {
    assert.ok(blueprint.name.trim().length > 0, `${blueprint.id} needs a name`);
    assert.ok(blueprint.description.trim().length > 0, `${blueprint.id} needs a description`);
    assert.ok(
      blueprint.max_concurrency >= 1 && blueprint.max_concurrency <= 8,
      `${blueprint.id} concurrency must be within the server limit`,
    );
    assert.ok(blueprint.roles.length >= 2, `${blueprint.id} needs at least 2 roles`);
  }
});

test('every blueprint produces a valid acyclic DAG with non-empty prompts for a goal', () => {
  const goal = 'Ship a dark-mode toggle with persisted preferences';
  for (const blueprint of TEAM_BLUEPRINTS) {
    const tasks = buildBlueprintTasks(blueprint, goal);
    assert.equal(tasks.length, blueprint.roles.length, `${blueprint.id} expands every role`);
    for (const task of tasks) {
      assert.ok(task.id.trim().length > 0, `${blueprint.id}: task id must be non-empty`);
      assert.ok(task.role.trim().length > 0, `${blueprint.id}: role for ${task.id} must be non-empty`);
      assert.ok(task.prompt.trim().length > 0, `${blueprint.id}: prompt for ${task.id} must be non-empty`);
      assert.ok(task.prompt.includes(goal), `${blueprint.id}: ${task.id} prompt must carry the goal`);
    }
    assert.deepEqual(
      validateTeamTasks(tasks),
      [],
      `${blueprint.id} must be a valid acyclic DAG`,
    );
  }
});

test('blueprints match their intended parallel structure', () => {
  const fullstack = buildBlueprintTasks(findBlueprint('fullstack'), 'goal');
  assert.deepEqual(
    fullstack.find((t) => t.id === 'backend')?.depends_on,
    ['architect'],
  );
  assert.deepEqual(
    fullstack.find((t) => t.id === 'frontend')?.depends_on,
    ['architect'],
  );
  assert.equal(fullstack.find((t) => t.id === 'frontend')?.write_isolated, true);
  assert.deepEqual(
    fullstack.find((t) => t.id === 'qa')?.depends_on,
    ['backend', 'frontend'],
  );
  // Architect leads, backend + frontend fan out in parallel, then QA, then reviewer.
  assert.deepEqual(
    pipelineLevels(fullstack).map((level) => level.map((t) => t.id)),
    [['architect'], ['backend', 'frontend'], ['qa'], ['reviewer']],
  );

  const swarm = buildBlueprintTasks(findBlueprint('swarm'), 'goal');
  assert.equal(swarm.length, 7);
  assert.ok(swarm.filter((t) => /^worker-/.test(t.id)).every((t) => t.write_isolated));
  assert.deepEqual(
    pipelineLevels(swarm).map((level) => level.map((t) => t.id)),
    [
      ['lead'],
      ['worker-1', 'worker-2', 'worker-3', 'worker-4'],
      ['verifier'],
      ['integrator'],
    ],
  );

  const research = buildBlueprintTasks(findBlueprint('research'), 'goal');
  assert.equal(pipelineLevels(research).length, 2);
  assert.equal(pipelineLevels(research)[0].length, 3);

  const audit = buildBlueprintTasks(findBlueprint('audit'), 'goal');
  assert.deepEqual(
    pipelineLevels(audit).map((level) => level.map((t) => t.id)),
    [['debugger', 'security'], ['fixer'], ['regression-qa']],
  );
});

test('interpolatePrompt handles templated and goal-less prompts', () => {
  assert.equal(interpolatePrompt('Goal: {goal}\n\nBuild it.', '  a thing  '), 'Goal: a thing\n\nBuild it.');
  assert.equal(interpolatePrompt('Do the task.', 'a thing'), 'Goal: a thing\n\nDo the task.');
  assert.equal(interpolatePrompt('  Goal: {goal}  ', ''), 'Goal: {goal}');
});

test('validateTeamTasks catches duplicates, unknown deps and cycles', () => {
  const ok = [
    { id: 'a', role: 'A', prompt: 'p', depends_on: [], write_isolated: false },
    { id: 'b', role: 'B', prompt: 'p', depends_on: ['a'], write_isolated: false },
  ];
  assert.deepEqual(validateTeamTasks(ok), []);

  const duplicate = [...ok, { ...ok[0] }];
  assert.ok(validateTeamTasks(duplicate).some((m) => /Duplicate/.test(m)));

  const unknownDep = [ok[0], { ...ok[1], depends_on: ['ghost'] }];
  assert.ok(validateTeamTasks(unknownDep).some((m) => /unknown task/.test(m)));

  const cyclic = [
    { ...ok[0], depends_on: ['b'] },
    ok[1],
  ];
  assert.ok(validateTeamTasks(cyclic).some((m) => /cycle/.test(m)));

  assert.ok(validateTeamTasks([ok[0]]).some((m) => /at least 2 tasks/.test(m)));
});
