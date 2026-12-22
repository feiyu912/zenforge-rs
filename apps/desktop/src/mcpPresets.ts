import type { McpPreset } from './api.ts';

/** Category pill for presets marked `featured: true`. */
export const FEATURED_CATEGORY = 'Featured';

/** Canonical order of category pills; unknown categories sort alphabetically after these. */
const CATEGORY_ORDER = [
  'All',
  FEATURED_CATEGORY,
  'Docs & Search',
  'Coding',
  'Browser',
  'Data & Cloud',
  'Data',
  'Productivity',
  'Design',
];

/** Ordered category pills for the preset directory, derived from the loaded presets. */
export function presetCategories(presets: McpPreset[]): string[] {
  const present = new Set<string>();
  let hasFeatured = false;
  for (const preset of presets) {
    if (preset.featured) hasFeatured = true;
    if (preset.category) present.add(preset.category);
  }
  const known = CATEGORY_ORDER.filter((cat) => {
    if (cat === 'All') return true;
    if (cat === FEATURED_CATEGORY) return hasFeatured;
    return present.has(cat);
  });
  const unknown = Array.from(present)
    .filter((cat) => !CATEGORY_ORDER.includes(cat))
    .sort((a, b) => a.localeCompare(b));
  return [...known, ...unknown];
}

/** True when the preset's name, description, category, command or homepage matches the query. */
export function presetMatchesQuery(preset: McpPreset, query: string): boolean {
  const q = query.trim().toLowerCase();
  if (!q) return true;
  const haystack = [
    preset.name,
    preset.description,
    preset.category,
    preset.command,
    ...(preset.args ?? []),
    preset.homepage ?? '',
    ...(preset.env_vars ?? []),
  ];
  return haystack.some((value) => value.toLowerCase().includes(q));
}

/** Apply a category pill + free-text query to the preset catalog. */
export function filterPresets(
  presets: McpPreset[],
  category: string,
  query: string,
): McpPreset[] {
  const active = category || 'All';
  return presets.filter((preset) => {
    const matchesCategory =
      active === 'All' ||
      (active === FEATURED_CATEGORY ? preset.featured : preset.category === active);
    return matchesCategory && presetMatchesQuery(preset, query);
  });
}

/**
 * Recommended display order: featured first, then the rest, preserving the
 * server's original order within each group.
 */
export function sortRecommendedPresets(presets: McpPreset[]): McpPreset[] {
  const featured = presets.filter((preset) => preset.featured);
  const rest = presets.filter((preset) => !preset.featured);
  return [...featured, ...rest];
}

/** Hostname without `www.` for compact homepage links. */
export function homepageHost(url?: string | null): string {
  if (!url) return '';
  try {
    return new URL(url).hostname.replace(/^www\./, '');
  } catch {
    return url;
  }
}
