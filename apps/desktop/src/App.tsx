import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ApiError,
  api,
  applyLiveEvent,
  emptyLiveState,
  getToken,
  setToken,
  WebSocketMux,
  type ApprovalItem,
  type HistoryEvent,
  type ImageInput,
  type LiveRunState,
  type ModelConfig,
  type ParsedBotDraft,
  type RunSummary,
  type RuntimeConfig,
  type SkillInfo,
  type ThemeId,
  type TurnImageMeta,
  type WsMuxFrame,
} from './api';
import Sidebar, { type NavSection } from './components/Sidebar';
import ChatView, { type InspectAgentInfo, type SandboxMode } from './components/ChatView';
import RightPanel, { type InspectedAgent, type RightTab } from './components/RightPanel';
import ExtensionsView from './components/ExtensionsView';
import ComputerControlView from './components/ComputerControlView';
import BotsView from './components/BotsView';
import TeamsView from './components/TeamsView';
import SettingsModal, { type SettingsSectionId } from './components/SettingsModal';

const THEME_KEY = 'zf_theme';
const THEMES: ThemeId[] = ['warm-cream', 'obsidian', 'midnight', 'pure-light'];

function readTheme(): ThemeId {
  try {
    const stored = localStorage.getItem(THEME_KEY);
    if (stored && (THEMES as string[]).includes(stored)) return stored as ThemeId;
  } catch {
    /* ignore */
  }
  return 'warm-cream';
}

const ACTIVE_STATUSES = new Set(['running', 'pending', 'waiting_approval']);

function isActiveStatus(status?: string | null): boolean {
  return !!status && ACTIVE_STATUSES.has(status);
}

const clamp = (value: number, min: number, max: number) => Math.min(max, Math.max(min, value));

function isUnauthorized(err: unknown): boolean {
  return err instanceof ApiError && err.status === 401;
}

/** Best-effort device label for `POST /pairing/complete` from the UA. */
function guessDeviceName(): string {
  const ua = typeof navigator !== 'undefined' ? navigator.userAgent || '' : '';
  if (/iPhone/i.test(ua)) return 'iPhone';
  if (/iPad/i.test(ua)) return 'iPad';
  if (/Android/i.test(ua)) return 'Android';
  if (/Macintosh/i.test(ua)) return 'Mac';
  if (/Windows/i.test(ua)) return 'Windows';
  return 'Mobile Browser';
}

export function App() {
  const [theme, setThemeState] = useState<ThemeId>(readTheme);
  const [section, setSection] = useState<NavSection>('chat');
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [settingsSection, setSettingsSection] = useState<SettingsSectionId>('appearance');
  const openSettings = useCallback((section: SettingsSectionId = 'appearance') => {
    setSettingsSection(section);
    setSettingsOpen(true);
  }, []);

  const [runs, setRuns] = useState<RunSummary[]>([]);
  const [activeRunId, setActiveRunId] = useState<string | null>(null);
  const [history, setHistory] = useState<HistoryEvent | null>(null);
  const [historyLoading, setHistoryLoading] = useState(false);
  const [liveState, setLiveState] = useState<LiveRunState>(() => emptyLiveState());
  const [lastTokensPerSec, setLastTokensPerSec] = useState<number | null>(null);
  const [streamingRunId, setStreamingRunId] = useState<string | null>(null);

  const [approvals, setApprovals] = useState<ApprovalItem[]>([]);
  const [botUnreadCount, setBotUnreadCount] = useState(0);
  const [runtimeConfig, setRuntimeConfig] = useState<RuntimeConfig | null>(null);
  const [modelConfig, setModelConfig] = useState<ModelConfig | null>(null);
  const [activeWorkspace, setActiveWorkspace] = useState('');
  const [knownWorkspaces, setKnownWorkspaces] = useState<string[]>([]);
  const [sandboxMode, setSandboxModeState] = useState<SandboxMode>('default');
  const [deviceToken, setDeviceToken] = useState<string>(() => getToken());

  const [sidebarWidth, setSidebarWidth] = useState(264);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const [rightOpen, setRightOpen] = useState(false);
  const [rightWidth, setRightWidth] = useState(340);
  const [rightTab, setRightTab] = useState<RightTab>('changes');
  const [controlMode, setControlMode] = useState(false);
  const [inspectedAgent, setInspectedAgent] = useState<InspectedAgent | null>(null);
  const [previewUrl, setPreviewUrl] = useState<string | null>(null);
  const [detectedPreviewUrls, setDetectedPreviewUrls] = useState<string[]>([]);
  const [skills, setSkills] = useState<SkillInfo[]>([]);
  const [dragging, setDragging] = useState<'left' | 'right' | null>(null);
  const [mobileDrawerOpen, setMobileDrawerOpen] = useState(false);

  // Pairing state: a LAN phone that has no device token yet gets HTTP 401 on
  // `/runs` and is shown a centered "Pair This Device" card. The initial
  // `?pair=<code>` link from the QR code is exchanged automatically.
  const [pairingRequired, setPairingRequired] = useState(false);
  const [pairBusy, setPairBusy] = useState(false);
  const [pairError, setPairError] = useState<string | null>(null);
  const [pairCode, setPairCode] = useState('');
  const [reconnectNonce, setReconnectNonce] = useState(0);

  // "Save as Bot": a routine draft distilled from a finished run, handed to
  // BotsView which opens the create modal prefilled; once created we select
  // the new bot via `initialBotId`.
  const [savingAsBot, setSavingAsBot] = useState(false);
  const [botDraft, setBotDraft] = useState<ParsedBotDraft | null>(null);
  const [selectBotId, setSelectBotId] = useState<string | null>(null);
  const [toast, setToast] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    api
      .skills()
      .then((res) => {
        if (!cancelled) setSkills(res.skills ?? []);
      })
      .catch(() => {
        /* skills are optional */
      });
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    if (!toast) return;
    const timer = window.setTimeout(() => setToast(null), 3200);
    return () => window.clearTimeout(timer);
  }, [toast]);

  const wsRef = useRef<WebSocketMux | null>(null);
  const activeRunIdRef = useRef<string | null>(null);
  const lastSeqRef = useRef<number | null>(null);
  const finishingRef = useRef<boolean>(false);
  const lastTokensPerSecRef = useRef<number | null>(null);
  const seenInboxIdsRef = useRef<Set<string> | null>(null);

  activeRunIdRef.current = activeRunId;

  // Remember the latest valid output speed so it stays visible in the composer
  // toolbar after the turn finishes (until the conversation changes).
  useEffect(() => {
    const speed = liveState.tokensPerSec;
    if (speed != null && Number.isFinite(speed) && speed > 0) {
      lastTokensPerSecRef.current = speed;
      setLastTokensPerSec(speed);
    }
  }, [liveState.tokensPerSec]);

  const setTheme = useCallback((next: ThemeId) => {
    setThemeState(next);
    try {
      localStorage.setItem(THEME_KEY, next);
    } catch {
      /* ignore */
    }
  }, []);

  useEffect(() => {
    document.documentElement.setAttribute('data-theme', theme);
  }, [theme]);

  const refreshRuns = useCallback(async () => {
    try {
      const res = await api.runs();
      setPairingRequired(false);
      setRuns(res.runs ?? []);
      const workspaces = Array.from(
        new Set(
          (res.runs ?? [])
            .map((r) => r.workspace)
            .filter((w): w is string => typeof w === 'string' && w.length > 0),
        ),
      );
      setKnownWorkspaces((prev) => Array.from(new Set([...prev, ...workspaces])));
    } catch (err) {
      // A 401 with no token stored means this LAN browser still needs a
      // pairing; a stale 401 that raced a just-completed pairing is ignored.
      if (isUnauthorized(err) && !getToken()) setPairingRequired(true);
      /* keep last list */
    }
  }, []);

  const refreshApprovals = useCallback(async () => {
    try {
      const res = await api.approvals();
      setApprovals(res.approvals ?? []);
    } catch {
      /* ignore */
    }
  }, []);

  const refreshBotInbox = useCallback(async () => {
    try {
      const res = await api.botsInbox();
      const items = res.items ?? [];
      setBotUnreadCount(res.unread_count ?? 0);
      const seen = seenInboxIdsRef.current;
      if (!seen) {
        // Seed on first load so existing unread items do not re-notify.
        seenInboxIdsRef.current = new Set(items.map((it) => it.id));
        return;
      }
      for (const item of items) {
        if (seen.has(item.id)) continue;
        seen.add(item.id);
        if (
          !item.read &&
          typeof Notification !== 'undefined' &&
          Notification.permission === 'granted'
        ) {
          try {
            new Notification(`${item.bot_name || 'Bot'}: ${item.title || 'New update'}`, {
              body: item.summary || undefined,
            });
          } catch {
            /* notification failures are non-fatal */
          }
        }
      }
    } catch {
      /* ignore */
    }
  }, []);

  const loadInitial = useCallback(async () => {
    await Promise.all([
      refreshRuns(),
      refreshApprovals(),
      refreshBotInbox(),
      api
        .getRuntimeConfig()
        .then((cfg) => {
          setRuntimeConfig(cfg);
          if (cfg.workspace_root) {
            setActiveWorkspace(cfg.workspace_root);
            setKnownWorkspaces((prev) => Array.from(new Set([...prev, cfg.workspace_root as string])));
          }
          if (cfg.sandbox_mode) setSandboxModeState(cfg.sandbox_mode as SandboxMode);
        })
        .catch(() => {}),
      api
        .getModelConfig()
        .then((cfg) => setModelConfig(cfg))
        .catch(() => {}),
    ]);
  }, [refreshRuns, refreshApprovals, refreshBotInbox]);

  useEffect(() => {
    const timer = window.setInterval(() => void refreshBotInbox(), 15000);
    return () => window.clearInterval(timer);
  }, [refreshBotInbox]);

  const loadHistory = useCallback(async (id: string): Promise<HistoryEvent | null> => {
    setHistoryLoading(true);
    try {
      const event = await api.runHistory(id);
      setHistory(event);
      if (typeof event.last_seq === 'number') {
        lastSeqRef.current = event.last_seq;
      }
      return event;
    } catch {
      setHistory(null);
      return null;
    } finally {
      setHistoryLoading(false);
    }
  }, []);

  const handleRunTerminal = useCallback(
    async (runId: string) => {
      if (finishingRef.current) return;
      finishingRef.current = true;
      try {
        let nextHistory: HistoryEvent | null = null;
        try {
          nextHistory = await api.runHistory(runId);
        } catch {
          nextHistory = null;
        }
        if (activeRunIdRef.current === runId) {
          if (nextHistory) {
            setHistory(nextHistory);
            if (typeof nextHistory.last_seq === 'number') {
              lastSeqRef.current = nextHistory.last_seq;
            }
          }
          setLiveState((prev) => ({
            ...emptyLiveState(runId),
            tokensPerSec: prev.tokensPerSec ?? lastTokensPerSecRef.current,
          }));
          setStreamingRunId(null);
          wsRef.current?.unsubscribeRun();
        }
        void refreshRuns();
      } finally {
        finishingRef.current = false;
      }
    },
    [refreshRuns],
  );

  const handlerRef = useRef<(frame: WsMuxFrame) => void>(() => {});
  handlerRef.current = (frame: WsMuxFrame) => {
    if (frame.op === 'snapshot') {
      const data = frame.data as unknown;
      if (frame.stream === 'approvals') {
        setApprovals(Array.isArray(data) ? (data as ApprovalItem[]) : []);
      }
      return;
    }
    if (frame.stream !== 'run' && frame.op !== 'eof') return;

    if (frame.op === 'eof') {
      const runId = activeRunIdRef.current;
      if (runId) void handleRunTerminal(runId);
      return;
    }

    if (frame.op === 'event') {
      const record = frame.data as { seq?: number; event?: { type?: string; run_id?: string } } | undefined;
      const inner = record?.event;
      const type = inner?.type ?? '';
      const eventRunId: string | undefined =
        inner?.run_id ?? (typeof frame.run_id === 'string' ? frame.run_id : undefined);
      if (typeof record?.seq === 'number') lastSeqRef.current = record.seq;

      setLiveState((prev) => {
        if (eventRunId && prev.runId && eventRunId !== prev.runId) return prev;
        return applyLiveEvent(prev, frame);
      });

      if (type === 'run_completed' || type === 'run_failed' || type === 'run_cancelled') {
        const runId = eventRunId ?? activeRunIdRef.current;
        if (runId) {
          setStreamingRunId((cur) => (cur === runId ? null : cur));
          void handleRunTerminal(runId);
        }
      }
    }
  };

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'b') {
        e.preventDefault();
        setSidebarCollapsed((v) => !v);
      }
      if (e.key === 'Escape') {
        setMobileDrawerOpen(false);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  useEffect(() => {
    const ws = new WebSocketMux(() => {
      ws.subscribeSnapshot('approvals');
      ws.subscribeSnapshot('jobs');
      const activeRun = activeRunIdRef.current;
      if (activeRun) ws.subscribeRun(activeRun, lastSeqRef.current ?? undefined);
    });
    wsRef.current = ws;
    const off = ws.onFrame((frame) => handlerRef.current(frame));
    void loadInitial();
    return () => {
      off();
      ws.close();
      wsRef.current = null;
    };
  }, [loadInitial, reconnectNonce]);

  const handleSelectRun = useCallback(
    async (id: string) => {
      setSection('chat');
      setMobileDrawerOpen(false);
      if (id === activeRunIdRef.current && history) return;
      wsRef.current?.unsubscribeRun();
      if (id !== activeRunIdRef.current) {
        lastTokensPerSecRef.current = null;
        setLastTokensPerSec(null);
      }
      setActiveRunId(id);
      setStreamingRunId(null);
      setLiveState(emptyLiveState(id));
      setInspectedAgent(null);
      lastSeqRef.current = null;
      const event = await api.runHistory(id).catch(() => null);
      if (activeRunIdRef.current !== id) return;
      setHistory(event);
      setHistoryLoading(false);
      if (event) {
        setRuns((prev) => prev.map((r) => (r.run_id === id ? { ...r, status: event.status ?? r.status } : r)));
        const status = event.status ?? runs.find((r) => r.run_id === id)?.status;
        if (isActiveStatus(status)) {
          setLiveState({ ...emptyLiveState(id), runId: id, isStreaming: true });
          setStreamingRunId(id);
          wsRef.current?.subscribeRun(id);
        } else {
          setLiveState(emptyLiveState(id));
          setStreamingRunId(null);
        }
      }
    },
    [history, runs],
  );

  const handleNewConversation = useCallback(() => {
    wsRef.current?.unsubscribeRun();
    setSection('chat');
    setActiveRunId(null);
    setHistory(null);
    lastTokensPerSecRef.current = null;
    setLastTokensPerSec(null);
    setLiveState(emptyLiveState());
    setStreamingRunId(null);
    lastSeqRef.current = null;
    setInspectedAgent(null);
  }, []);

  const handleDeleteRun = useCallback(
    async (runId: string) => {
      wsRef.current?.unsubscribeRun();
      setRuns((prev) => prev.filter((run) => run.run_id !== runId));
      try {
        await api.deleteRun(runId);
      } catch (err) {
        const message = err instanceof Error ? err.message : String(err);
        setToast(message);
        void refreshRuns();
        return;
      }
      if (activeRunIdRef.current === runId) {
        activeRunIdRef.current = null;
        setActiveRunId(null);
        setHistory(null);
        setHistoryLoading(false);
        lastTokensPerSecRef.current = null;
        setLastTokensPerSec(null);
        setLiveState(emptyLiveState());
        setStreamingRunId(null);
        lastSeqRef.current = null;
        setInspectedAgent(null);
      }
    },
    [refreshRuns],
  );

  const handleInspectAgent = useCallback((info: InspectAgentInfo) => {
    setInspectedAgent({ ...info });
    setRightTab('agents');
    setRightOpen(true);
  }, []);

  const handleInspectDesktop = useCallback(() => {
    setSection('computer');
    setMobileDrawerOpen(false);
  }, []);

  const handleOpenPreview = useCallback((url: string) => {
    setPreviewUrl(url);
    setDetectedPreviewUrls((prev) => (prev.includes(url) ? prev : [url, ...prev].slice(0, 12)));
    setRightTab('preview');
    setRightOpen(true);
  }, []);

  const handleSaveAsBot = useCallback(async () => {
    const runId = activeRunIdRef.current;
    if (!runId || savingAsBot) return;
    setSavingAsBot(true);
    try {
      const res = await api.saveRunAsBot(runId, { create: false });
      if (res.created === false && res.draft) {
        setBotDraft(res.draft);
        setSelectBotId(null);
        setSection('automations');
      }
    } catch (err) {
      setToast(err instanceof Error ? err.message : 'Could not distill this conversation');
    } finally {
      setSavingAsBot(false);
    }
  }, [savingAsBot]);

  const handleSubmit = useCallback(
    async (prompt: string, images?: ImageInput[], optimisticImages?: TurnImageMeta[]) => {
      const trimmed = prompt.trim();
      if (!trimmed && (!images || images.length === 0)) return;
      setSection('chat');

      const currentId = activeRunIdRef.current;
      const afterSeq = currentId
        ? (history?.last_seq ?? lastSeqRef.current ?? undefined)
        : undefined;
      if (!currentId) {
        lastSeqRef.current = null;
      }
      setLiveState((prev) => ({
        ...emptyLiveState(currentId),
        runId: currentId,
        isStreaming: true,
        isThinking: true,
        inputTokens: prev.inputTokens,
        outputTokens: prev.outputTokens,
        totalTokens: prev.totalTokens,
        tokensPerSec: currentId ? lastTokensPerSecRef.current : null,
      }));

      try {
        if (currentId) {
          setHistory((prev) => {
            const nextTurns = prev?.turns
              ? [...prev.turns, { user: trimmed, steps: [], answer: '', images: optimisticImages }]
              : undefined;
            return {
              seq: prev?.seq ?? afterSeq ?? 0,
              last_seq: prev?.last_seq ?? afterSeq,
              title: prev?.title ?? trimmed,
              status: 'running',
              turn_count: (prev?.turn_count ?? 0) + 1,
              workspace: prev?.workspace ?? activeWorkspace,
              workspace_name: prev?.workspace_name,
              messages: [...(prev?.messages ?? []), { role: 'user', content: trimmed }],
              turns: nextTurns,
              usage: prev?.usage,
              context: prev?.context,
            };
          });
          await api.continueRun(currentId, trimmed, images);
          setStreamingRunId(currentId);
          wsRef.current?.subscribeRun(currentId, afterSeq);
          void refreshRuns();
        } else {
          const res = await api.createRun(trimmed, images);
          const newId = res.run_id;
          activeRunIdRef.current = newId;
          setActiveRunId(newId);
          setHistory({
            seq: 0,
            title: trimmed,
            status: 'running',
            turn_count: 1,
            workspace: activeWorkspace || null,
            messages: [{ role: 'user', content: trimmed }],
            turns: [{ user: trimmed, steps: [], answer: '', images: optimisticImages }],
          });
          setLiveState({ ...emptyLiveState(newId), runId: newId, isStreaming: true, isThinking: true, tokensPerSec: null });
          setStreamingRunId(newId);
          wsRef.current?.subscribeRun(newId);
          void refreshRuns();
        }
      } catch (err) {
        const message = err instanceof Error ? err.message : String(err);
        setLiveState((prev) => ({ ...prev, isStreaming: false, isThinking: false, error: message }));
        setStreamingRunId(null);
      }
    },
    [activeWorkspace, history?.last_seq, refreshRuns],
  );

  const handleStop = useCallback(() => {
    const id = activeRunIdRef.current;
    if (!id) return;
    wsRef.current?.cancelRun(id);
    api.cancelRun(id).catch(() => {});
  }, []);

  const handleClear = useCallback(() => {
    setLiveState((prev) => ({ ...prev, error: null }));
  }, []);

  const handleHistoryUpdated = useCallback((nextHistory: HistoryEvent) => {
    setHistory(nextHistory);
    if (typeof nextHistory.last_seq === 'number') {
      lastSeqRef.current = nextHistory.last_seq;
    }
  }, []);

  const handleResolveApproval = useCallback(
    async (id: string, decision: 'approved' | 'denied') => {
      setApprovals((prev) => prev.filter((a) => a.id !== id));
      try {
        await api.resolveApproval(id, decision);
        wsRef.current?.resolveApproval(id, decision === 'approved');
      } catch {
        void refreshApprovals();
      }
    },
    [refreshApprovals],
  );

  const handleModelConfigChange = useCallback((cfg: ModelConfig) => {
    setModelConfig(cfg);
    api.setModelConfig(cfg).catch(() => {});
  }, []);

  const handleSandboxModeChange = useCallback((mode: SandboxMode) => {
    setSandboxModeState(mode);
    api
      .setRuntimeConfig({ workspace_root: activeWorkspace || undefined, sandbox_mode: mode })
      .catch(() => {});
  }, [activeWorkspace]);

  const handleWorkspaceChange = useCallback((workspace: string) => {
    setActiveWorkspace(workspace);
    setKnownWorkspaces((prev) => Array.from(new Set([...prev, workspace])));
    api.setRuntimeConfig({ workspace_root: workspace }).catch(() => {});
  }, []);

  const handleDeviceTokenChange = useCallback((token: string) => {
    setDeviceToken(token);
    setToken(token);
    if (token) {
      setPairingRequired(false);
      setPairError(null);
    }
    setReconnectNonce((n) => n + 1);
  }, []);

  const completePairing = useCallback(
    async (rawCode: string) => {
      const code = rawCode.replace(/\D/g, '').slice(0, 6);
      if (code.length !== 6) {
        setPairError('Enter the 6-digit pairing code from the desktop app.');
        return;
      }
      setPairBusy(true);
      setPairError(null);
      try {
        const res = await api.pairingComplete(code, guessDeviceName());
        if (!res?.token) throw new Error('Pairing did not return a device token.');
        setDeviceToken(res.token);
        setToken(res.token);
        setPairingRequired(false);
        setPairCode('');
        setReconnectNonce((n) => n + 1);
      } catch (err) {
        setPairError(err instanceof Error ? err.message : String(err));
      } finally {
        setPairBusy(false);
      }
    },
    [],
  );

  // Auto-pair from a QR link: `/?pair=123456` exchanges the code for a device
  // token, persists it, strips the param, reconnects WS and loads data.
  const autoPairRef = useRef(false);
  useEffect(() => {
    if (autoPairRef.current) return;
    let code: string | null = null;
    try {
      code = new URLSearchParams(window.location.search).get('pair');
    } catch {
      code = null;
    }
    if (!code) return;
    autoPairRef.current = true;
    const clean = code.replace(/\D/g, '').slice(0, 6);
    if (clean.length !== 6) {
      try {
        window.history.replaceState(null, '', window.location.pathname);
      } catch {
        /* ignore */
      }
      return;
    }
    setPairBusy(true);
    setPairError(null);
    api
      .pairingComplete(clean, guessDeviceName())
      .then((res) => {
        if (res?.token) {
          setDeviceToken(res.token);
          setToken(res.token);
          setPairingRequired(false);
          setReconnectNonce((n) => n + 1);
        }
      })
      .catch((err) => {
        setPairingRequired(true);
        setPairError(err instanceof Error ? err.message : String(err));
      })
      .finally(() => {
        try {
          window.history.replaceState(null, '', window.location.pathname);
        } catch {
          /* ignore */
        }
        setPairBusy(false);
      });
  }, []);

  const startDrag = useCallback(
    (which: 'left' | 'right') => (ev: React.MouseEvent) => {
      ev.preventDefault();
      const startX = ev.clientX;
      const startLeft = sidebarWidth;
      const startRight = rightWidth;
      setDragging(which);

      const onMove = (e: MouseEvent) => {
        const dx = e.clientX - startX;
        if (which === 'left') {
          setSidebarWidth(clamp(startLeft + dx, 200, 380));
        } else {
          setRightWidth(clamp(startRight - dx, 280, 520));
        }
      };
      const onUp = () => {
        setDragging(null);
        document.removeEventListener('mousemove', onMove);
        document.removeEventListener('mouseup', onUp);
        document.body.style.userSelect = '';
        document.body.style.cursor = '';
      };
      document.body.style.userSelect = 'none';
      document.body.style.cursor = 'col-resize';
      document.addEventListener('mousemove', onMove);
      document.addEventListener('mouseup', onUp);
    },
    [sidebarWidth, rightWidth],
  );

  const isStreaming = useMemo(
    () => liveState.isStreaming || liveState.isThinking || streamingRunId != null,
    [liveState.isStreaming, liveState.isThinking, streamingRunId],
  );

  const pendingApprovals = approvals.length;

  // Pairing gate: an unpaired LAN browser (HTTP 401 on `/runs`) sees a
  // centered card to enter the 6-digit code manually, mirroring the QR flow.
  if (pairingRequired) {
    return (
      <div className="zf-pair-screen" data-theme={theme}>
        <form
          className="zf-pair-card"
          onSubmit={(e) => {
            e.preventDefault();
            void completePairing(pairCode);
          }}
        >
          <div className="zf-pair-mark">Z</div>
          <h1 className="zf-pair-title">Pair This Device</h1>
          <p className="zf-pair-sub">
            Enter the 6-digit code shown in ZenForge on your desktop (Settings → Devices →
            Generate Pairing QR), or scan the QR code with your phone.
          </p>
          <input
            className="zf-pair-input"
            inputMode="numeric"
            autoComplete="one-time-code"
            pattern="[0-9]*"
            maxLength={6}
            placeholder="000000"
            value={pairCode}
            onChange={(e) => setPairCode(e.target.value.replace(/\D/g, '').slice(0, 6))}
            disabled={pairBusy}
            aria-label="6-digit pairing code"
          />
          {pairError && <div className="zf-pair-error">{pairError}</div>}
          <button
            type="submit"
            className="zf-btn primary zf-pair-submit"
            disabled={pairBusy || pairCode.length !== 6}
          >
            {pairBusy ? 'Connecting…' : 'Connect'}
          </button>
        </form>
      </div>
    );
  }

  return (
    <div className="zf-shell" data-theme={theme}>
      {mobileDrawerOpen && (
        <div
          className="zf-mobile-backdrop"
          onClick={() => setMobileDrawerOpen(false)}
          aria-hidden
        />
      )}
      <Sidebar
        section={section}
        onSection={(next) => {
          setSection(next);
          setMobileDrawerOpen(false);
        }}
        onOpenSettings={() => setSettingsOpen(true)}
        onNewConversation={() => {
          handleNewConversation();
          setMobileDrawerOpen(false);
        }}
        runs={runs}
        activeRunId={activeRunId}
        streamingRunId={streamingRunId}
        onSelectRun={(id) => void handleSelectRun(id)}
        collapsed={sidebarCollapsed}
        onToggleCollapse={() => setSidebarCollapsed((c) => !c)}
        activeWorkspace={activeWorkspace}
        knownWorkspaces={knownWorkspaces}
        onWorkspaceChange={handleWorkspaceChange}
        width={sidebarWidth}
        mobileOpen={mobileDrawerOpen}
        onMobileClose={() => setMobileDrawerOpen(false)}
        botUnreadCount={botUnreadCount}
        onDeleteRun={(runId) => void handleDeleteRun(runId)}
      />

      {!sidebarCollapsed && (
        <div
          className={`zf-split-handle${dragging === 'left' ? ' dragging' : ''}`}
          onMouseDown={startDrag('left')}
          role="separator"
          aria-orientation="vertical"
          aria-label="Resize sidebar"
        />
      )}

      {(section === 'chat' || controlMode) && (
        <div style={section === 'chat' ? { display: 'contents' } : { display: 'none' }}>
          <ChatView
            runs={runs}
            activeRunId={activeRunId}
            history={history}
            historyLoading={historyLoading}
            liveState={liveState}
            lastTokensPerSec={lastTokensPerSec}
            isStreaming={isStreaming}
            onSubmit={(prompt, images, optimisticImages) =>
              void handleSubmit(prompt, images, optimisticImages)
            }
            onStop={handleStop}
            onHistoryUpdated={handleHistoryUpdated}
            onNewConversation={handleNewConversation}
            onOpenSettings={() => openSettings('appearance')}
            onManageModels={() => openSettings('models')}
            onClear={handleClear}
            activeWorkspace={activeWorkspace}
            gitBranch={runtimeConfig?.git_branch ?? null}
            modelConfig={modelConfig}
            onModelConfigChange={handleModelConfigChange}
            sandboxMode={sandboxMode}
            onSandboxModeChange={handleSandboxModeChange}
            rightOpen={rightOpen}
            onToggleRight={() => setRightOpen((o) => !o)}
            pendingApprovals={pendingApprovals}
            onOpenMobileMenu={() => setMobileDrawerOpen(true)}
            onInspectAgent={handleInspectAgent}
            onInspectDesktop={handleInspectDesktop}
            onSaveAsBot={() => void handleSaveAsBot()}
            savingAsBot={savingAsBot}
            onOpenPreview={handleOpenPreview}
            skills={skills}
            controlMode={controlMode}
            onControlModeChange={setControlMode}
          />
        </div>
      )}

      {section === 'computer' && (
        <div className="zf-main">
          <ComputerControlView onLaunchControlMode={() => setControlMode(true)} />
        </div>
      )}

      {section === 'automations' && (
        <div className="zf-main">
          <BotsView
            initialBotId={selectBotId}
            initialDraft={botDraft}
            onInitialBotConsumed={() => setSelectBotId(null)}
            onBotCreated={(bot) => {
              setBotDraft(null);
              setSelectBotId(bot.id);
              setToast(`Saved "${bot.name}" as a Bot routine`);
            }}
            onDraftDismissed={() => setBotDraft(null)}
          />
        </div>
      )}

      {section === 'teams' && (
        <div className="zf-main">
          <TeamsView />
        </div>
      )}

      {section === 'extensions' && (
        <div className="zf-main">
          <ExtensionsView />
        </div>
      )}

      {rightOpen && section === 'chat' && (
        <>
          <div
            className={`zf-split-handle${dragging === 'right' ? ' dragging' : ''}`}
            onMouseDown={startDrag('right')}
            role="separator"
            aria-orientation="vertical"
            aria-label="Resize right panel"
          />
          <aside
            className="zf-panel"
            style={{
              width: rightWidth,
              flex: '0 0 auto',
              minWidth: 280,
              maxWidth: 520,
              display: 'flex',
              flexDirection: 'column',
              borderLeft: 'none',
              overflow: 'hidden',
            }}
          >
            <RightPanel
              activeTab={rightTab}
              onTabChange={setRightTab}
              approvals={approvals}
              onResolveApproval={handleResolveApproval}
              onClose={() => setRightOpen(false)}
              activeRunId={activeRunId}
              inspectedAgent={inspectedAgent}
              previewUrl={previewUrl}
              onPreviewUrlChange={setPreviewUrl}
              detectedPreviewUrls={detectedPreviewUrls}
            />
          </aside>
        </>
      )}

      <SettingsModal
        open={settingsOpen}
        onClose={() => setSettingsOpen(false)}
        initialSection={settingsSection}
        onModelConfigChange={setModelConfig}
        theme={theme}
        onThemeChange={setTheme}
        deviceToken={deviceToken}
        onDeviceTokenChange={handleDeviceTokenChange}
        onPairComplete={completePairing}
      />

      {toast && (
        <div className="zf-toast" role="status">
          {toast}
        </div>
      )}
    </div>
  );
}

export default App;
