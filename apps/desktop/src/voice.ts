import { useCallback, useEffect, useRef, useState } from 'react';

export type VoiceEngine = 'macos' | 'server' | 'web' | 'none';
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

function hasMicCapture(): boolean {
  if (typeof navigator === 'undefined') return false;
  return (
    typeof navigator.mediaDevices?.getUserMedia === 'function' &&
    (typeof AudioContext !== 'undefined' ||
      typeof (window as any)?.webkitAudioContext !== 'undefined')
  );
}

export function detectVoiceEngine(): VoiceEngine {
  if (nativeVoiceHandler()) return 'macos';
  if (browserRecognitionCtor()) return 'web';
  return 'none';
}

// ---------- Local-first server ASR (`/voice/status` + `/voice/transcribe`) ----------

// Same resolution as api.ts: embedded WebView loads the server UI on http(s),
// while a Vite dev server on another origin targets loopback 8787.
const IS_EMBEDDED_ORIGIN =
  typeof window !== 'undefined' &&
  (window.location.protocol === 'http:' || window.location.protocol === 'https:');
const RELAY_PREFIX_RE = /^(\/r\/[^/]+)/;
function voiceApiBase(): string {
  if (!IS_EMBEDDED_ORIGIN) return 'http://127.0.0.1:8787';
  const m = typeof window !== 'undefined' ? window.location.pathname.match(RELAY_PREFIX_RE) : null;
  return m ? m[1] : '';
}

function voiceAuthHeaders(extra: Record<string, string> = {}): Record<string, string> {
  let token = '';
  try {
    token = localStorage.getItem('zf_device_token') ?? '';
  } catch {
    token = '';
  }
  return token ? { ...extra, Authorization: `Bearer ${token}` } : extra;
}

/** Probe `GET /voice/status`; true when a local or remote ASR backend is configured. */
export async function probeServerAsr(): Promise<boolean> {
  if (typeof fetch !== 'function') return false;
  try {
    const res = await fetch(`${voiceApiBase()}/voice/status`, {
      headers: voiceAuthHeaders(),
    });
    if (!res.ok) return false;
    const data = (await res.json()) as { available?: unknown } | null;
    return data?.available === true;
  } catch {
    return false;
  }
}

/** Build a 44-byte RIFF/WAVE header for 16-bit mono PCM at `sampleRate`. */
function wavHeader(dataSize: number, sampleRate: number): Uint8Array {
  const header = new ArrayBuffer(44);
  const view = new DataView(header);
  const writeTag = (offset: number, tag: string) => {
    for (let i = 0; i < tag.length; i += 1) view.setUint8(offset + i, tag.charCodeAt(i));
  };
  const channels = 1;
  const bitsPerSample = 16;
  writeTag(0, 'RIFF');
  view.setUint32(4, 36 + dataSize, true);
  writeTag(8, 'WAVE');
  writeTag(12, 'fmt ');
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, channels, true);
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * channels * (bitsPerSample / 8), true);
  view.setUint16(32, channels * (bitsPerSample / 8), true);
  view.setUint16(34, bitsPerSample, true);
  writeTag(36, 'data');
  view.setUint32(40, dataSize, true);
  return new Uint8Array(header);
}

function concatBytes(chunks: Uint8Array[]): Uint8Array {
  let total = 0;
  for (const chunk of chunks) total += chunk.length;
  const out = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.length;
  }
  return out;
}

function bytesToBase64(bytes: Uint8Array): string {
  let binary = '';
  const step = 0x8000;
  for (let i = 0; i < bytes.length; i += step) {
    binary += String.fromCharCode(...bytes.subarray(i, i + step));
  }
  return btoa(binary);
}

interface ServerAsrSession {
  stop: () => void;
  abort: () => void;
}

/**
 * Records 16kHz mono PCM via AudioContext + ScriptProcessorNode, wraps it as a
 * WAV in memory, and POSTs it to `/voice/transcribe`. An energy VAD auto-submits
 * after ~1.1s of silence once speech was detected; `stop()` submits immediately.
 */
function startServerAsrSession(options: {
  onPartial: (text: string) => void;
  onFinal: (text: string) => void;
  onLevel: (level: number) => void;
  onListening: (listening: boolean) => void;
  onError: (message: string) => void;
}): ServerAsrSession {
  const { onPartial, onFinal, onLevel, onListening, onError } = options;
  const TARGET_RATE = 16000;
  const SPEECH_THRESHOLD = 0.035;
  const SILENCE_THRESHOLD = 0.01;
  const SPEECH_HOLD_SEC = 0.22;
  const SILENCE_LIMIT_SEC = 1.1;
  const MIN_SPEECH_SEC = 0.3;

  let closed = false;
  let submitted = false;
  let stream: MediaStream | null = null;
  let ctx: AudioContext | null = null;
  let source: MediaStreamAudioSourceNode | null = null;
  let processor: ScriptProcessorNode | null = null;
  let sink: GainNode | null = null;
  const pcmChunks: Uint8Array[] = [];
  let speechDetected = false;
  let speechAccum = 0;
  let speechTotal = 0;
  let silenceAccum = 0;
  let lastLevelAt = 0;

  const teardown = () => {
    if (processor) {
      try {
        processor.disconnect();
      } catch {
        // ignore
      }
      processor.onaudioprocess = null;
      processor = null;
    }
    if (source) {
      try {
        source.disconnect();
      } catch {
        // ignore
      }
      source = null;
    }
    if (sink) {
      try {
        sink.disconnect();
      } catch {
        // ignore
      }
      sink = null;
    }
    if (stream) {
      for (const track of stream.getTracks()) {
        try {
          track.stop();
        } catch {
          // ignore
        }
      }
      stream = null;
    }
    if (ctx) {
      try {
        void ctx.close();
      } catch {
        // ignore
      }
      ctx = null;
    }
  };

  const submit = () => {
    if (submitted || closed) return;
    submitted = true;
    teardown();
    if (pcmChunks.length === 0) {
      onListening(false);
      onError('No speech was captured.');
      return;
    }
    if (speechTotal < MIN_SPEECH_SEC) {
      // Ambient noise was too short to be an utterance: discard silently.
      pcmChunks.length = 0;
      onListening(false);
      onLevel(0);
      return;
    }
    const pcm = concatBytes(pcmChunks);
    pcmChunks.length = 0;
    const wav = new Uint8Array(44 + pcm.length);
    wav.set(wavHeader(pcm.length, TARGET_RATE), 0);
    wav.set(pcm, 44);
    onPartial('Transcribing…');
    onLevel(0);
    void fetch(`${voiceApiBase()}/voice/transcribe`, {
      method: 'POST',
      headers: voiceAuthHeaders({ 'Content-Type': 'application/json' }),
      body: JSON.stringify({ audio_base64: bytesToBase64(wav), language: 'auto' }),
    })
      .then(async (res) => {
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const data = (await res.json()) as { text?: unknown };
        const text = typeof data?.text === 'string' ? data.text.trim() : '';
        closed = true;
        if (text) {
          onFinal(text);
        } else {
          onPartial('');
        }
        onListening(false);
      })
      .catch((err) => {
        closed = true;
        onLevel(0);
        onListening(false);
        onError(err instanceof Error ? err.message : 'Voice transcription failed.');
      });
  };

  const onProcess = (input: AudioBuffer) => {
    if (closed || submitted) return;
    const inputRate = input.sampleRate;
    const frames = input.length;
    const channels = input.numberOfChannels;
    // Mix to mono float and compute RMS on the raw input.
    const mono = new Float32Array(frames);
    for (let c = 0; c < channels; c += 1) {
      const data = input.getChannelData(c);
      for (let i = 0; i < frames; i += 1) mono[i] += data[i];
    }
    if (channels > 1) {
      for (let i = 0; i < frames; i += 1) mono[i] /= channels;
    }

    let sumSq = 0;
    for (let i = 0; i < frames; i += 1) sumSq += mono[i] * mono[i];
    const rms = Math.sqrt(sumSq / Math.max(1, frames));

    const now = performance.now();
    if (now - lastLevelAt >= 66) {
      lastLevelAt = now;
      onLevel(Math.pow(Math.min(1, rms * 6), 0.6));
    }

    // Linear resample to 16kHz and quantize to Int16 PCM.
    const ratio = inputRate / TARGET_RATE;
    const outLen = Math.max(1, Math.floor(frames / ratio));
    const pcm = new Int16Array(outLen);
    for (let i = 0; i < outLen; i += 1) {
      const src = i * ratio;
      const lo = Math.min(frames - 1, Math.floor(src));
      const hi = Math.min(frames - 1, lo + 1);
      const frac = src - lo;
      const sample = mono[lo] * (1 - frac) + mono[hi] * frac;
      const clamped = Math.max(-1, Math.min(1, sample));
      pcm[i] = Math.round(clamped * 32767);
    }
    // Little-endian byte copy of the Int16 PCM.
    const bytes = new Uint8Array(outLen * 2);
    const view = new DataView(bytes.buffer);
    for (let i = 0; i < outLen; i += 1) view.setInt16(i * 2, pcm[i], true);
    pcmChunks.push(bytes);

    const duration = frames / inputRate;
    if (!speechDetected) {
      if (rms >= SPEECH_THRESHOLD) {
        speechAccum += duration;
        if (speechAccum >= SPEECH_HOLD_SEC) {
          speechDetected = true;
          speechTotal += speechAccum;
          silenceAccum = 0;
        }
      } else {
        speechAccum = 0;
      }
    } else {
      if (rms >= SPEECH_THRESHOLD) {
        speechTotal += duration;
      }
      if (rms < SILENCE_THRESHOLD) {
        silenceAccum += duration;
        if (silenceAccum >= SILENCE_LIMIT_SEC) submit();
      } else {
        silenceAccum = 0;
      }
    }
  };

  navigator.mediaDevices
    .getUserMedia({ audio: true })
    .then((mediaStream) => {
      if (closed) {
        for (const track of mediaStream.getTracks()) {
          try {
            track.stop();
          } catch {
            // ignore
          }
        }
        return;
      }
      stream = mediaStream;
      const AudioCtxCtor: typeof AudioContext =
        typeof AudioContext !== 'undefined' ? AudioContext : (window as any).webkitAudioContext;
      ctx = new AudioCtxCtor();
      const context = ctx;
      source = context.createMediaStreamSource(mediaStream);
      processor = context.createScriptProcessor(4096, 1, 1);
      processor.onaudioprocess = (event) => {
        if (closed || submitted) return;
        onProcess(event.inputBuffer);
      };
      sink = context.createGain();
      sink.gain.value = 0;
      source.connect(processor);
      processor.connect(sink);
      sink.connect(context.destination);
      if (context.state === 'suspended') {
        void context.resume().catch(() => {});
      }
      onListening(true);
    })
    .catch((err) => {
      if (closed) return;
      closed = true;
      teardown();
      onListening(false);
      onError(err instanceof Error ? err.message : 'Unable to access the microphone.');
    });

  return {
    stop: () => {
      if (closed) return;
      if (!speechDetected) {
        // Nothing said yet: cancel without submitting.
        closed = true;
        teardown();
        onListening(false);
        onLevel(0);
        return;
      }
      submit();
    },
    abort: () => {
      if (closed) return;
      closed = true;
      teardown();
      onListening(false);
      onLevel(0);
    },
  };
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

  const [engine, setEngine] = useState<VoiceEngine>(() => detectVoiceEngine());
  const [listening, setListening] = useState(false);
  const [level, setLevel] = useState(0);
  const [error, setError] = useState<string | null>(null);

  const engineRef = useRef(engine);
  engineRef.current = engine;

  // The engine that would run if no local ASR backend were configured —
  // `detectVoiceEngine()` ignores `/voice/status`, so this is `'macos'`,
  // `'web'`, or `'none'`.
  const [fallbackEngine] = useState<VoiceEngine>(() => detectVoiceEngine());

  const localeRef = useRef<VoiceLocale>(locale);
  localeRef.current = locale;

  const onPartialRef = useRef(onPartial);
  onPartialRef.current = onPartial;
  const onFinalRef = useRef(onFinal);
  onFinalRef.current = onFinal;
  const onListeningChangeRef = useRef(onListeningChange);
  onListeningChangeRef.current = onListeningChange;

  const webRecRef = useRef<SpeechRecognitionAlt | null>(null);
  const serverSessionRef = useRef<ServerAsrSession | null>(null);
  const listeningRef = useRef(false);
  listeningRef.current = listening;

  const setListeningState = useCallback((next: boolean) => {
    setListening((prev) => (prev === next ? prev : next));
    onListeningChangeRef.current?.(next);
  }, []);

  // Probe `/voice/status` on mount for non-macOS browsers/WebViews. When an ASR
  // backend is configured (local worker, installed venv, or remote endpoint)
  // and mic capture is available, prefer the `'server'` engine; otherwise keep
  // the existing SpeechRecognition engine.
  useEffect(() => {
    if (fallbackEngine === 'macos') return;
    let cancelled = false;
    if (!hasMicCapture()) return;
    void probeServerAsr().then((available) => {
      if (cancelled) return;
      if (available) setEngine('server');
    });
    return () => {
      cancelled = true;
    };
  }, [fallbackEngine]);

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
    const session = serverSessionRef.current;
    if (session) {
      serverSessionRef.current = null;
      session.stop();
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

    if (engineRef.current === 'server') {
      if (serverSessionRef.current) return;
      serverSessionRef.current = startServerAsrSession({
        onPartial: (text) => onPartialRef.current?.(text),
        onFinal: (text) => onFinalRef.current?.(text),
        onLevel: (next) => setLevel(next),
        onListening: (next) => {
          if (!next) serverSessionRef.current = null;
          setListeningState(next);
          if (!next) setLevel(0);
        },
        onError: (message) => setError(message),
      });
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
