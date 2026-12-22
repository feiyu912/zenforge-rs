import test from 'node:test';
import assert from 'node:assert/strict';
import {
  api,
  apiBasePrefix,
  applyLiveEvent,
  emptyLiveState,
  getToken,
  liveTokensPerSec,
  MAX_REPORTED_TOKENS_PER_SEC,
  tryAutoPairFromUrl,
  withApiPrefix,
} from './api.ts';

test('tool execution time is excluded from generation speed', () => {
  let t = 1_000;
  let state = emptyLiveState('run-1');
  state = applyLiveEvent(state, { type: 'run_started', run_id: 'run-1' }, t);

  // First generation burst: 350 chars over 400ms -> 350 / 3.5 / 0.4 = 250 tok/s.
  t += 400;
  state = applyLiveEvent(state, { type: 'model_delta', content: 'x'.repeat(350) }, t);
  const firstBurst = state.tokensPerSec ?? 0;
  assert.ok(Math.abs(firstBurst - 250) < 1, `expected ~250 tok/s, got ${firstBurst}`);

  // A tool call runs for 15 seconds; the speed clock must stop.
  t += 15_000;
  state = applyLiveEvent(
    state,
    { type: 'tool_call', call_id: 'c1', name: 'shell', args: { command: 'sleep 15' } },
    t,
  );
  assert.equal(state.streamStartMs, null);
  assert.equal(state.outputChars, 0);
  assert.equal(state.stepChars, 0);
  assert.equal(state.tokensPerSec, firstBurst, 'last speed badge is preserved');

  // The tool finishes; still no generation clock.
  t += 10;
  state = applyLiveEvent(
    state,
    { type: 'tool_result', call_id: 'c1', output: 'done', is_error: false },
    t,
  );
  assert.equal(state.streamStartMs, null);
  assert.equal(state.tokensPerSec, firstBurst);

  // Second generation burst: 350 chars over 400ms again -> 250 tok/s, NOT
  // 350 / 3.5 / 15.8s = ~6.3 tok/s.
  t += 400;
  state = applyLiveEvent(state, { type: 'model_delta', content: 'y'.repeat(350) }, t);
  const secondBurst = state.tokensPerSec ?? 0;
  assert.ok(
    Math.abs(secondBurst - 250) < 1,
    `tool wait must not drag speed down; got ${secondBurst}`,
  );
  assert.ok(liveTokensPerSec(state, t) !== null);
});

test('reported usage measures only the step tokens against the burst window', () => {
  let t = 10_000;
  let state = emptyLiveState('run-2');
  state = applyLiveEvent(state, { type: 'run_started', run_id: 'run-2' }, t);

  // Step 1: a short streamed burst, then exact usage of 100 tokens.
  t += 500;
  state = applyLiveEvent(state, { type: 'model_delta', content: 'a'.repeat(40) }, t);
  t += 500;
  state = applyLiveEvent(
    state,
    { type: 'model_response', content: 'a'.repeat(40), usage: { input_tokens: 10, output_tokens: 100 } },
    t,
  );
  // 100 tokens / 1.0s = 100 tok/s.
  assert.ok(
    state.tokensPerSec != null && Math.abs(state.tokensPerSec - 100) < 1,
    `expected ~100 tok/s from reported usage, got ${state.tokensPerSec}`,
  );
  assert.equal(state.streamStartMs, null, 'step boundary resets the burst timer');

  // Tool work happens, then a second step whose provider usage is 150 tokens.
  t += 20_000;
  state = applyLiveEvent(state, { type: 'tool_call', call_id: 'c2', name: 'shell', args: {} }, t);
  state = applyLiveEvent(state, { type: 'tool_result', call_id: 'c2', output: 'ok' }, t + 5);

  t += 10_000;
  state = applyLiveEvent(state, { type: 'model_delta', content: 'b'.repeat(60) }, t);
  t += 600;
  state = applyLiveEvent(
    state,
    { type: 'model_response', content: 'b'.repeat(60), usage: { input_tokens: 12, output_tokens: 150 } },
    t,
  );
  // 150 / 0.6s = 250 tok/s, never 150 / 21s.
  assert.ok(
    state.tokensPerSec != null && Math.abs(state.tokensPerSec - 250) < 1,
    `expected ~250 tok/s for the second step, got ${state.tokensPerSec}`,
  );
});

test('reported usage accepts the step delta and clamps to the reported ceiling', () => {
  let t = 50_000;
  let state = emptyLiveState('run-3');
  state = applyLiveEvent(state, { type: 'run_started', run_id: 'run-3' }, t);

  t += 400;
  state = applyLiveEvent(
    state,
    { type: 'usage', usage: { input_tokens: 20, output_tokens: 200 } },
    t,
  );
  // 200 / 0.4s = 500 tok/s (under the 1000 ceiling).
  assert.ok(
    state.tokensPerSec != null && Math.abs(state.tokensPerSec - 500) < 1,
    `expected ~500 tok/s, got ${state.tokensPerSec}`,
  );

  let fast = emptyLiveState('run-4');
  t = 60_000;
  fast = applyLiveEvent(fast, { type: 'run_started', run_id: 'run-4' }, t);
  t += 350;
  fast = applyLiveEvent(fast, { type: 'model_delta', content: 'z'.repeat(30) }, t);
  t += 1;
  fast = applyLiveEvent(
    fast,
    { type: 'model_response', content: 'z'.repeat(30), usage: { input_tokens: 1, output_tokens: 9999 } },
    t,
  );
  assert.equal(fast.tokensPerSec, MAX_REPORTED_TOKENS_PER_SEC);
});

test('computer-session APIs hit the /computer/session routes with the right shapes', async () => {
  const calls: Array<{ url: string; init: RequestInit }> = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
    calls.push({ url: String(input), init: init ?? {} });
    return new Response(
      JSON.stringify({ ok: true, active: true, session: null, steered: true, stopped: true, session_id: 'sess-1', goal: 'open the terminal' }),
      {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      },
    );
  }) as typeof fetch;

  try {
    const status = await api.computerSession();
    assert.equal(status.active, true);

    const started = await api.startComputerSession('open the terminal', {
      max_steps: 8,
      max_duration_s: 30,
      confirmed: true,
    });
    assert.equal(started.session_id, 'sess-1');
    assert.equal(started.goal, 'open the terminal');

    const steer = await api.steerComputerSession('click the blue button');
    assert.equal(steer.steered, true);

    const stopped = await api.stopComputerSession();
    assert.equal(stopped.stopped, true);
  } finally {
    globalThis.fetch = originalFetch;
  }

  assert.equal(calls.length, 4);
  assert.ok(calls[0].url.endsWith('/computer/session'));
  assert.equal(calls[0].init.method, 'GET');

  assert.ok(calls[1].url.endsWith('/computer/session/start'));
  assert.equal(calls[1].init.method, 'POST');
  assert.deepEqual(JSON.parse(String(calls[1].init.body)), {
    goal: 'open the terminal',
    max_steps: 8,
    max_duration_s: 30,
    confirmed: true,
  });

  assert.ok(calls[2].url.endsWith('/computer/session/steer'));
  assert.equal(calls[2].init.method, 'POST');
  assert.deepEqual(JSON.parse(String(calls[2].init.body)), { prompt: 'click the blue button' });

  assert.ok(calls[3].url.endsWith('/computer/session/stop'));
  assert.equal(calls[3].init.method, 'POST');
});

function withFakeWindow<T>(
  location: { pathname: string; search: string; protocol: string; host?: string },
  fn: () => T,
): T {
  const g = globalThis as Record<string, unknown>;
  const hadWindow = Object.prototype.hasOwnProperty.call(g, 'window');
  const prevWindow = g.window;
  g.window = {
    location: { href: `https://relay.test${location.pathname}`, ...location },
    history: { replaceState: () => {} },
  };
  try {
    return fn();
  } finally {
    if (hadWindow) g.window = prevWindow;
    else delete g.window;
  }
}

test('apiBasePrefix detects the Cloudflare relay prefix only under /r/<host_id>', () => {
  assert.equal(withFakeWindow({ pathname: '/', search: '', protocol: 'https:' }, apiBasePrefix), '');
  assert.equal(
    withFakeWindow({ pathname: '/runs', search: '', protocol: 'https:' }, apiBasePrefix),
    '',
  );
  assert.equal(
    withFakeWindow({ pathname: '/r/zf_abc123', search: '', protocol: 'https:' }, apiBasePrefix),
    '/r/zf_abc123',
  );
  assert.equal(
    withFakeWindow({ pathname: '/r/zf_abc123/', search: '', protocol: 'https:' }, apiBasePrefix),
    '/r/zf_abc123',
  );
  assert.equal(
    withFakeWindow({ pathname: '/r/zf_abc123/index.html', search: '', protocol: 'https:' }, apiBasePrefix),
    '/r/zf_abc123',
  );
});

test('withApiPrefix prefixes root-relative paths and leaves absolute URLs alone', () => {
  withFakeWindow({ pathname: '/r/zf_abc123/', search: '', protocol: 'https:' }, () => {
    assert.equal(withApiPrefix('/artifacts/run-1'), '/r/zf_abc123/artifacts/run-1');
    assert.equal(withApiPrefix('/runs'), '/r/zf_abc123/runs');
    assert.equal(withApiPrefix('https://cdn.example/x'), 'https://cdn.example/x');
  });
  withFakeWindow({ pathname: '/', search: '', protocol: 'http:' }, () => {
    assert.equal(withApiPrefix('/artifacts/run-1'), '/artifacts/run-1');
  });
});

test('API requests carry the relay prefix under /r/<host_id>/', async () => {
  const calls: Array<{ url: string; init: RequestInit }> = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
    calls.push({ url: String(input), init: init ?? {} });
    return new Response(JSON.stringify({ runs: [] }), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    });
  }) as typeof fetch;

  try {
    withFakeWindow({ pathname: '/r/zf_abc123/', search: '', protocol: 'https:' }, () => {
      // Fire and flush inside the fake-window scope so apiBasePrefix() resolves.
      return api.runs();
    });
  } finally {
    globalThis.fetch = originalFetch;
  }

  assert.equal(calls.length, 1);
  // `API_BASE` is resolved once at import time; under Node it points at the
  // loopback backend, while the relay prefix is always appended to the path.
  assert.ok(
    calls[0].url === '/r/zf_abc123/runs' || calls[0].url.endsWith('/r/zf_abc123/runs'),
    `expected relay-prefixed /runs, got ${calls[0].url}`,
  );
});

test('tryAutoPairFromUrl exchanges ?pair=<code> for a token and strips the param', async () => {
  const calls: Array<{ url: string; init: RequestInit }> = [];
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (input: string | URL | Request, init?: RequestInit) => {
    calls.push({ url: String(input), init: init ?? {} });
    return new Response(JSON.stringify({ token: 'dev-token-xyz' }), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    });
  }) as typeof fetch;

  const replaced: string[] = [];
  const g = globalThis as Record<string, unknown>;
  const storage = new Map<string, string>();
  g.window = {
    location: {
      href: 'https://relay.test/r/zf_abc123/?pair=123456',
      pathname: '/r/zf_abc123/',
      search: '?pair=123456',
      protocol: 'https:',
      host: 'relay.test',
    },
    history: {
      replaceState: (_s: unknown, _t: unknown, url: string) => replaced.push(String(url)),
    },
    addEventListener: () => {},
    removeEventListener: () => {},
    setTimeout: () => 0,
    clearTimeout: () => {},
  };
  g.localStorage = {
    getItem: (k: string) => (storage.has(k) ? storage.get(k)! : null),
    setItem: (k: string, v: string) => storage.set(k, v),
    removeItem: (k: string) => storage.delete(k),
  };

  let paired = false;
  try {
    paired = await tryAutoPairFromUrl();
    assert.equal(getToken(), 'dev-token-xyz');
    assert.equal(replaced.length, 1);
    assert.equal(replaced[0], '/r/zf_abc123/');
  } finally {
    globalThis.fetch = originalFetch;
    delete g.window;
    delete g.localStorage;
  }

  assert.equal(paired, true);
  assert.equal(calls.length, 1);
  assert.ok(
    calls[0].url === '/r/zf_abc123/pairing/complete' ||
      calls[0].url.endsWith('/r/zf_abc123/pairing/complete'),
    `expected relay-prefixed pairing complete, got ${calls[0].url}`,
  );
  assert.equal(calls[0].init.method, 'POST');
  assert.deepEqual(JSON.parse(String(calls[0].init.body)), {
    code: '123456',
    device_name: 'Mobile Browser',
  });
});
