import { useCallback, useEffect, useRef, useState } from 'react';

export type VoiceEngine = 'macos' | 'web' | 'none';
export type VoiceLocale = 'zh-CN' | 'en-US';

export interface VoiceEvent {
  type:
    | 'status'
    | 'level'
    | 'partial'
    | 'final'
    | 'error'
    | 'hotkey'
    | 'control_submit'
    | 'control_stop'
    | 'control_mic_toggle'
    | 'control_exit';
  state?: 'listening' | 'idle';
  level?: number;
  text?: string;
  message?: string;
  action?: string;
}

export type VoiceHudState = 'listening' | 'working' | 'idle';

export interface VoiceHudPayload {
  visible: boolean;
  state: VoiceHudState;
  text: string;
  statusText?: string;
  listening?: boolean;
  clearInput?: boolean;
}

export type ControlBarEvent =
  | { type: 'control_submit'; text: string }
  | { type: 'control_stop' }
  | { type: 'control_mic_toggle' }
  | { type: 'control_exit' };

export interface UseVoiceInputOptions {
  locale?: VoiceLocale;
  onPartial?: (text: string) => void;
  onFinal?: (text: string) => void;
  onListeningChange?: (listening: boolean) => void;
}

export interface UseVoiceInputResult {
  supported: boolean;
  listening: boolean;
  level: number;
  error: string | null;
  engine: VoiceEngine;
  start: () => void;
  stop: () => void;
  toggle: () => void;
}

/** Imperative controls exposed from VoiceButton so a parent (ChatView)
 * can drive continuous hands-free listening without duplicating the hook. */
export interface VoiceInputControl {
  supported: boolean;
  listening: boolean;
  engine: VoiceEngine;
  start: () => void;
  stop: () => void;
}

interface ZfVoiceHandler {
  postMessage: (message: {
    action: 'start' | 'stop' | 'hud' | 'enter_control_mode' | 'exit_control_mode';
    locale?: string;
    visible?: boolean;
    state?: VoiceHudState;
    text?: string;
    statusText?: string;
    listening?: boolean;
    clearInput?: boolean;
    hideMainWindow?: boolean;
  }) => void;
}

interface SpeechRecognitionAlt {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  onresult: ((event: any) => void) | null;
  onerror: ((event: any) => void) | null;
  onend: (() => void) | null;
  start: () => void;
  stop: () => void;
  abort: () => void;
}

type SpeechRecognitionCtor = new () => SpeechRecognitionAlt;

declare global {
  interface Window {
    webkit?: {
      messageHandlers?: {
        zfVoice?: ZfVoiceHandler;
      };
    };
    __zfVoiceEvent?: (event: VoiceEvent) => void;
    SpeechRecognition?: SpeechRecognitionCtor;
    webkitSpeechRecognition?: SpeechRecognitionCtor;
  }
}

function nativeVoiceHandler(): ZfVoiceHandler | null {
  if (typeof window === 'undefined') return null;
  const handler = window.webkit?.messageHandlers?.zfVoice;
  return handler && typeof handler.postMessage === 'function' ? handler : null;
}

function browserRecognitionCtor(): SpeechRecognitionCtor | null {
  if (typeof window === 'undefined') return null;
  return window.SpeechRecognition ?? window.webkitSpeechRecognition ?? null;
}

export function detectVoiceEngine(): VoiceEngine {
  if (nativeVoiceHandler()) return 'macos';
  if (browserRecognitionCtor()) return 'web';
  return 'none';
}

// Event handlers registered by mounted voice hooks — `{ type: 'hotkey' }` and
// floating control bar actions are fanned out separately, everything else goes
// to the active hook.
const hotkeyListeners = new Set<(action: string) => void>();
const controlBarListeners = new Set<(event: ControlBarEvent) => void>();
const voiceEventListeners = new Set<(event: VoiceEvent) => void>();

function ensureBridge() {
  if (typeof window === 'undefined') return;
  if (_bridgeInstalled) return;
  _bridgeInstalled = true;
  window.__zfVoiceEvent = (event: VoiceEvent) => {
    if (!event || typeof event !== 'object') return;
    if (event.type === 'hotkey') {
      const action = typeof event.action === 'string' ? event.action : '';
      if (!action) return;
      for (const listener of Array.from(hotkeyListeners)) {
        try {
          listener(action);
        } catch {
          // a listener must never break the event bridge
        }
      }
      return;
    }
    if (
      event.type === 'control_submit' ||
      event.type === 'control_stop' ||
      event.type === 'control_mic_toggle' ||
      event.type === 'control_exit'
    ) {
      const barEvent: ControlBarEvent =
        event.type === 'control_submit'
          ? { type: 'control_submit', text: typeof event.text === 'string' ? event.text : '' }
          : { type: event.type };
      for (const listener of Array.from(controlBarListeners)) {
        try {
          listener(barEvent);
        } catch {
          // a listener must never break the event bridge
        }
      }
      return;
    }
    for (const listener of Array.from(voiceEventListeners)) {
      try {
        listener(event);
      } catch {
        // a listener must never break the event bridge
      }
    }
  };
}

let _bridgeInstalled = false;

/** Mirror hands-free / control bar status to the native floating capsule. */
export function sendVoiceHud(payload: VoiceHudPayload): void {
  if (typeof window === 'undefined') return;
  const browserWindow = window as any;
  const handler = browserWindow.webkit?.messageHandlers?.zfVoice;
  if (!handler || typeof handler.postMessage !== 'function') return;
  try {
    handler.postMessage({
      action: 'hud',
      visible: payload.visible,
      state: payload.state,
      text: payload.text,
      statusText: payload.statusText ?? '',
      listening: payload.listening ?? payload.state === 'listening',
      clearInput: payload.clearInput ?? false,
    });
  } catch {
    // HUD bridge is best-effort
  }
}

/** Switch the macOS shell into Skydive-style floating Control Mode. */
export function enterControlMode(hideMainWindow = true): void {
  const handler = nativeVoiceHandler();
  if (!handler) return;
  try {
    handler.postMessage({ action: 'enter_control_mode', hideMainWindow });
  } catch {
    // best-effort
  }
}

/** Leave floating Control Mode and restore the main ZenForge window. */
export function exitControlMode(): void {
  const handler = nativeVoiceHandler();
  if (!handler) return;
  try {
    handler.postMessage({ action: 'exit_control_mode' });
  } catch {
    // best-effort
  }
}

/** Subscribe to interactive actions from the native floating Control Bar. */
export function onControlBarEvent(handler: (event: ControlBarEvent) => void): () => void {
  if (typeof window === 'undefined') return () => {};
  ensureBridge();
  controlBarListeners.add(handler);
  return () => {
    controlBarListeners.delete(handler);
  };
}

/** Subscribe to global hotkey actions emitted by the macOS shell. */
export function onVoiceHotkey(handler: (action: string) => void): () => void {
  if (typeof window === 'undefined') return () => {};
  ensureBridge();
  hotkeyListeners.add(handler);
  return () => {
    hotkeyListeners.delete(handler);
  };
}

export function useVoiceInput(options: UseVoiceInputOptions = {}): UseVoiceInputResult {
  const { locale = 'zh-CN', onPartial, onFinal, onListeningChange } = options;

  const [engine] = useState<VoiceEngine>(() => detectVoiceEngine());
  const [listening, setListening] = useState(false);
  const [level, setLevel] = useState(0);
  const [error, setError] = useState<string | null>(null);

  const localeRef = useRef<VoiceLocale>(locale);
  localeRef.current = locale;

  const onPartialRef = useRef(onPartial);
  onPartialRef.current = onPartial;
  const onFinalRef = useRef(onFinal);
  onFinalRef.current = onFinal;
  const onListeningChangeRef = useRef(onListeningChange);
  onListeningChangeRef.current = onListeningChange;

  const webRecRef = useRef<SpeechRecognitionAlt | null>(null);
  const listeningRef = useRef(false);
  listeningRef.current = listening;

  const setListeningState = useCallback((next: boolean) => {
    setListening((prev) => (prev === next ? prev : next));
    onListeningChangeRef.current?.(next);
  }, []);

  const stop = useCallback(() => {
    setLevel(0);
    setListeningState(false);
    const native = nativeVoiceHandler();
    if (native) {
      try {
        native.postMessage({ action: 'stop' });
      } catch {
        // underlying panel may have been torn down
      }
      return;
    }
    const rec = webRecRef.current;
    if (rec) {
      webRecRef.current = null;
      try {
        rec.onresult = null;
        rec.onerror = null;
        rec.onend = null;
        rec.stop();
      } catch {
        try {
          rec.abort();
        } catch {
          // ignore
        }
      }
    }
  }, [setListeningState]);

  const start = useCallback(() => {
    setError(null);

    const native = nativeVoiceHandler();
    if (native) {
      try {
        native.postMessage({ action: 'start', locale: localeRef.current });
      } catch (err) {
        setError(err instanceof Error ? err.message : 'Unable to reach the native voice input service.');
      }
      return;
    }

    const Ctor = browserRecognitionCtor();
    if (!Ctor) {
      setError('Voice input is not supported in this environment.');
      return;
    }
    if (webRecRef.current) return;

    try {
      const rec = new Ctor();
      rec.lang = localeRef.current;
      rec.continuous = false;
      rec.interimResults = true;

      rec.onresult = (event: any) => {
        const results = event?.results;
        if (!results) return;
        let interim = '';
        let finalText = '';
        for (let i = event.resultIndex ?? 0; i < results.length; i += 1) {
          const result = results[i];
          const transcript = result?.[0]?.transcript ?? '';
          if (result?.isFinal) {
            finalText += transcript;
          } else {
            interim += transcript;
          }
        }
        if (interim) onPartialRef.current?.(interim);
        if (finalText) onFinalRef.current?.(finalText);
      };

      rec.onerror = (event: any) => {
        const code = event?.error ? String(event.error) : 'unknown-error';
        const message =
          code === 'not-allowed' || code === 'service-not-allowed'
            ? 'Microphone or speech recognition permission was denied.'
            : code === 'no-speech'
              ? 'No speech was detected.'
              : `Speech recognition error: ${code}`;
        setError(message);
        setLevel(0);
        setListeningState(false);
        webRecRef.current = null;
      };

      rec.onend = () => {
        webRecRef.current = null;
        setLevel(0);
        setListeningState(false);
      };

      rec.start();
      webRecRef.current = rec;
      setListeningState(true);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to start voice input.');
      webRecRef.current = null;
      setListeningState(false);
    }
  }, [setListeningState]);

  const toggle = useCallback(() => {
    if (listeningRef.current) {
      stop();
    } else {
      start();
    }
  }, [start, stop]);

  // Native bridge events: window.__zfVoiceEvent(...), routed via the shared
  // bridge so hotkey listeners and the voice hook can coexist.
  useEffect(() => {
    if (engine !== 'macos') return;
    ensureBridge();
    const handler = (event: VoiceEvent) => {
      if (!event || typeof event !== 'object') return;
      switch (event.type) {
        case 'status':
          if (event.state === 'listening') {
            setListeningState(true);
            setError(null);
          } else {
            setListeningState(false);
            setLevel(0);
          }
          break;
        case 'level':
          setLevel(Math.min(1, Math.max(0, typeof event.level === 'number' ? event.level : 0)));
          break;
        case 'partial':
          if (typeof event.text === 'string') onPartialRef.current?.(event.text);
          break;
        case 'final':
          if (typeof event.text === 'string') onFinalRef.current?.(event.text);
          break;
        case 'error':
          setError(event.message ?? 'Voice input failed.');
          break;
        default:
          break;
      }
    };
    voiceEventListeners.add(handler);
    return () => {
      voiceEventListeners.delete(handler);
    };
  }, [engine, setListeningState]);

  // Ensure the microphone is released on unmount.
  useEffect(() => {
    return () => {
      stop();
    };
  }, [stop]);

  return {
    supported: engine !== 'none',
    listening,
    level,
    error,
    engine,
    start,
    stop,
    toggle,
  };
}
