import test from 'node:test';
import assert from 'node:assert/strict';
import { isZeroConfigPreset, presetEnvRequirements, type McpPreset } from './api.ts';
import {
  FEATURED_CATEGORY,
  filterPresets,
  homepageHost,
  presetCategories,
  presetMatchesQuery,
  sortRecommendedPresets,
} from './mcpPresets.ts';

const makePreset = (overrides: Partial<McpPreset>): McpPreset => ({
  name: 'Preset',
  command: 'npx',
  args: ['-y', 'some-mcp'],
  category: 'Coding',
  description: 'Does things',
  featured: false,
  ...overrides,
});

const samplePresets: McpPreset[] = [
  makePreset({
    name: 'Playwright Browser',
    category: 'Browser',
    featured: true,
    homepage: 'https://github.com/microsoft/playwright-mcp',
    env_vars: [],
  }),
  makePreset({
    name: 'GitHub',
    category: 'Coding',
    featured: true,
    env_vars: ['GITHUB_PERSONAL_ACCESS_TOKEN'],
    homepage: 'https://github.com/modelcontextprotocol/servers/tree/main/src/github',
  }),
  makePreset({
    name: 'Sequential Thinking',
    category: 'Productivity',
    featured: true,
    description: 'Structured multi-step reasoning scratchpad',
    env_vars: [],
  }),
  makePreset({
    name: 'Brave Search',
    category: 'Docs & Search',
    featured: true,
    env_vars: ['BRAVE_API_KEY'],
    homepage: 'https://github.com/modelcontextprotocol/servers/tree/main/src/brave-search',
  }),
  makePreset({
    name: 'Figma',
    category: 'Design',
    featured: true,
    env_vars: ['FIGMA_API_KEY'],
    homepage: 'https://github.com/GLips/Figma-Context-MCP',
  }),
  makePreset({
    name: 'Supabase',
    category: 'Data & Cloud',
    featured: true,
    env_vars: ['SUPABASE_ACCESS_TOKEN'],
    homepage: 'https://github.com/supabase-community/supabase-mcp',
  }),
  makePreset({
    name: 'Stripe',
    category: 'Data & Cloud',
    featured: false,
    env_vars: ['STRIPE_SECRET_KEY'],
  }),
  makePreset({
    name: 'Time',
    command: 'uvx',
    args: ['mcp-server-time'],
    category: 'Productivity',
    featured: false,
    description: 'Get the current time and convert between time zones.',
    env_vars: [],
  }),
  makePreset({
    name: 'Custom Thing',
    category: 'Automation',
    featured: false,
    args: ['--flag'],
    env_vars: [],
  }),
];

test('presetCategories puts All first, then Featured, known categories in canonical order, then unknown alphabetically', () => {
  const cats = presetCategories(samplePresets);
  assert.deepEqual(cats, [
    'All',
    FEATURED_CATEGORY,
    'Docs & Search',
    'Coding',
    'Browser',
    'Data & Cloud',
    'Productivity',
    'Design',
    'Automation',
  ]);
});

test('presetCategories omits Featured when no preset is featured', () => {
  const cats = presetCategories([makePreset({ category: 'Coding', featured: false })]);
  assert.deepEqual(cats, ['All', 'Coding']);
});

test('filterPresets with All keeps every preset and applies the query', () => {
  assert.equal(filterPresets(samplePresets, 'All', '').length, samplePresets.length);
  const timeMatches = filterPresets(samplePresets, 'All', 'time zones');
  assert.deepEqual(timeMatches.map((p) => p.name), ['Time']);
});

test('filterPresets with Featured returns only featured presets', () => {
  const featured = filterPresets(samplePresets, FEATURED_CATEGORY, '');
  assert.ok(featured.length > 0);
  assert.ok(featured.every((p) => p.featured));
  assert.equal(featured.length, samplePresets.filter((p) => p.featured).length);
});

test('filterPresets with a category pill filters by exact category', () => {
  const cloud = filterPresets(samplePresets, 'Data & Cloud', '');
  assert.deepEqual(cloud.map((p) => p.name), ['Supabase', 'Stripe']);
});

test('presetMatchesQuery searches name, description, category, command, args, homepage and env vars', () => {
  const figma = samplePresets.find((p) => p.name === 'Figma')!;
  assert.equal(presetMatchesQuery(figma, 'figma'), true);
  assert.equal(presetMatchesQuery(figma, 'design'), true);
  assert.equal(presetMatchesQuery(figma, 'FIGMA_API_KEY'), true);
  assert.equal(presetMatchesQuery(figma, 'github.com/glips'), true);
  assert.equal(presetMatchesQuery(figma, 'zzz-not-present'), false);
  assert.equal(presetMatchesQuery(figma, '   '), true);

  const time = samplePresets.find((p) => p.name === 'Time')!;
  assert.equal(presetMatchesQuery(time, 'uvx'), true);
  assert.equal(presetMatchesQuery(time, 'mcp-server-time'), true);
});

test('sortRecommendedPresets keeps featured first and preserves original order within groups', () => {
  const sorted = sortRecommendedPresets(samplePresets);
  const firstNonFeaturedIndex = sorted.findIndex((p) => !p.featured);
  assert.ok(firstNonFeaturedIndex > 0);
  assert.ok(sorted.slice(firstNonFeaturedIndex).every((p) => !p.featured));
  assert.deepEqual(
    sorted.filter((p) => !p.featured).map((p) => p.name),
    ['Stripe', 'Time', 'Custom Thing'],
  );
  assert.deepEqual(
    sorted.filter((p) => p.featured).map((p) => p.name),
    ['Playwright Browser', 'GitHub', 'Sequential Thinking', 'Brave Search', 'Figma', 'Supabase'],
  );
});

test('env-var helpers distinguish zero-config from API-key presets', () => {
  const github = samplePresets.find((p) => p.name === 'GitHub')!;
  const time = samplePresets.find((p) => p.name === 'Time')!;
  assert.deepEqual(presetEnvRequirements(github), ['GITHUB_PERSONAL_ACCESS_TOKEN']);
  assert.equal(isZeroConfigPreset(github), false);
  assert.deepEqual(presetEnvRequirements(time), []);
  assert.equal(isZeroConfigPreset(time), true);

  assert.deepEqual(presetEnvRequirements({ env_vars: undefined }), []);
  assert.equal(isZeroConfigPreset({ env_vars: undefined }), true);
  assert.deepEqual(presetEnvRequirements({ env_vars: ['  ', 'BRAVE_API_KEY', ''] }), ['BRAVE_API_KEY']);
  assert.equal(isZeroConfigPreset({ env_vars: ['  ', ''] }), true);
  assert.deepEqual(
    presetEnvRequirements({ env_vars: ['SLACK_BOT_TOKEN', 'SLACK_TEAM_ID'] as unknown as string[] }),
    ['SLACK_BOT_TOKEN', 'SLACK_TEAM_ID'],
  );
});

test('homepageHost strips www and falls back to the raw string on invalid URLs', () => {
  assert.equal(homepageHost('https://github.com/microsoft/playwright-mcp'), 'github.com');
  assert.equal(homepageHost('https://www.example.com/path'), 'example.com');
  assert.equal(homepageHost('not a url'), 'not a url');
  assert.equal(homepageHost(undefined), '');
  assert.equal(homepageHost(null), '');
});
