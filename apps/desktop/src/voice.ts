import { useCallback, useEffect, useRef, useState } from 'react';

export type VoiceEngine = 'macos' | 'web' | 'none';
export type VoiceLocale = 'zh-CN' | 'en-US';

export interface VoiceEvent {
  type: 'status' | 'level' | 'partial' | 'final' | 'error';
  state?: 'listening' | 'idle';
  level?: number;
  text?: string;
  message?: string;
}

export interface UseVoiceInputOptions {
  locale?: VoiceLocale;
  onPartial?: (text: string) => void;
  onFinal?: (text: string) => void;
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

interface ZfVoiceHandler {
  postMessage: (message: { action: 'start' | 'stop'; locale?: string }) => void;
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

export function useVoiceInput(options: UseVoiceInputOptions = {}): UseVoiceInputResult {
  const { locale = 'zh-CN', onPartial, onFinal } = options;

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

  const webRecRef = useRef<SpeechRecognitionAlt | null>(null);
  const listeningRef = useRef(false);
  listeningRef.current = listening;

  const stop = useCallback(() => {
    setLevel(0);
    setListening(false);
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
  }, []);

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
        setListening(false);
        webRecRef.current = null;
      };

      rec.onend = () => {
        webRecRef.current = null;
        setLevel(0);
        setListening(false);
      };

      rec.start();
      webRecRef.current = rec;
      setListening(true);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to start voice input.');
      webRecRef.current = null;
      setListening(false);
    }
  }, []);

  const toggle = useCallback(() => {
    if (listeningRef.current) {
      stop();
    } else {
      start();
    }
  }, [start, stop]);

  // Native bridge events: window.__zfVoiceEvent(...)
  useEffect(() => {
    if (engine !== 'macos') return;
    const handler = (event: VoiceEvent) => {
      if (!event || typeof event !== 'object') return;
      switch (event.type) {
        case 'status':
          if (event.state === 'listening') {
            setListening(true);
            setError(null);
          } else {
            setListening(false);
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
    window.__zfVoiceEvent = handler;
    return () => {
      if (window.__zfVoiceEvent === handler) {
        delete window.__zfVoiceEvent;
      }
    };
  }, [engine]);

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
