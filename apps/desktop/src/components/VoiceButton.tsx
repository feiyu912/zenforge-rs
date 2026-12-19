import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Mic, Radio } from 'lucide-react';
import {
  useVoiceInput,
  type VoiceInputControl,
  type VoiceLocale,
} from '../voice';

export interface VoiceButtonProps {
  locale?: VoiceLocale;
  onLocaleChange?: (locale: VoiceLocale) => void;
  onPartial?: (text: string) => void;
  onFinal?: (text: string) => void;
  /** Optional extra class names for layout integration. */
  className?: string;
  /** Hide the 中/EN locale toggle when the host supplies its own control. */
  hideLocaleToggle?: boolean;
  /** Continuous hands-free live voice mode (auto restart + pause auto-send). */
  handsFree?: boolean;
  onHandsFreeChange?: (next: boolean) => void;
  /** Called once controls exist so the host can start/stop listening. */
  onControl?: (control: VoiceInputControl) => void;
  /** Notifies the host whenever listening toggles on/off. */
  onListeningChange?: (listening: boolean) => void;
}

const BAR_COUNT = 4;

function clamp01(value: number): number {
  return Math.min(1, Math.max(0, value));
}

/**
 * Returns a height percentage (18..100) for a waveform bar driven by the live
 * normalized level. Each bar gets a slightly different response curve and a
 * deterministic idle shimmer so the waveform feels organic rather than flat.
 */
function barScale(level: number, index: number, phase: number): number {
  const weight = [0.82, 1.0, 0.74, 0.9][index] ?? 0.85;
  const shimmer = 0.5 + 0.5 * Math.sin(phase * 0.9 + index * 1.7);
  const driven = clamp01(level * weight * 1.35 + level * 0.35 * shimmer);
  return 0.18 + 0.82 * Math.pow(driven, 0.72);
}

export function VoiceButton({
  locale: localeProp,
  onLocaleChange,
  onPartial,
  onFinal,
  className,
  hideLocaleToggle,
  handsFree = false,
  onHandsFreeChange,
  onControl,
  onListeningChange,
}: VoiceButtonProps) {
  const [innerLocale, setInnerLocale] = useState<VoiceLocale>('zh-CN');
  const locale = localeProp ?? innerLocale;

  const { supported, listening, level, error, engine, start, stop, toggle } = useVoiceInput({
    locale,
    onPartial,
    onFinal,
    onListeningChange,
  });

  const [hovered, setHovered] = useState(false);
  const [showError, setShowError] = useState(false);
  const [phase, setPhase] = useState(0);
  const rafRef = useRef<number | null>(null);

  // Hand imperative controls up to the host (ChatView), stable per render.
  const controlRef = useRef<VoiceInputControl>({ supported, listening, engine, start, stop });
  controlRef.current = { supported, listening, engine, start, stop };
  const onControlRef = useRef(onControl);
  onControlRef.current = onControl;
  useEffect(() => {
    onControlRef.current?.({
      get supported() {
        return controlRef.current.supported;
      },
      get listening() {
        return controlRef.current.listening;
      },
      get engine() {
        return controlRef.current.engine;
      },
      start: () => controlRef.current.start(),
      stop: () => controlRef.current.stop(),
    });
  }, []);

  // Smoothly re-render the waveform while listening so bars animate.
  useEffect(() => {
    if (!listening) {
      if (rafRef.current != null) {
        cancelAnimationFrame(rafRef.current);
        rafRef.current = null;
      }
      setPhase(0);
      return;
    }
    let last = performance.now();
    const tick = (now: number) => {
      const dt = (now - last) / 1000;
      last = now;
      setPhase((p) => (p + dt) % (Math.PI * 2));
      rafRef.current = requestAnimationFrame(tick);
    };
    rafRef.current = requestAnimationFrame(tick);
    return () => {
      if (rafRef.current != null) {
        cancelAnimationFrame(rafRef.current);
        rafRef.current = null;
      }
    };
  }, [listening]);

  // Surface errors briefly as an inline tooltip, then dismiss.
  useEffect(() => {
    if (!error) {
      setShowError(false);
      return;
    }
    setShowError(true);
    const timer = window.setTimeout(() => setShowError(false), 5200);
    return () => window.clearTimeout(timer);
  }, [error]);

  const cycleLocale = () => {
    const next: VoiceLocale = locale === 'zh-CN' ? 'en-US' : 'zh-CN';
    if (onLocaleChange) {
      onLocaleChange(next);
    } else {
      setInnerLocale(next);
    }
  };

  const toggleHandsFree = useCallback(() => {
    onHandsFreeChange?.(!handsFree);
  }, [handsFree, onHandsFreeChange]);

  const bars = useMemo(
    () =>
      Array.from({ length: BAR_COUNT }, (_, i) => ({
        key: i,
        scale: listening ? barScale(level, i, phase) : 0.18,
      })),
    [level, phase, listening],
  );

  const localeLabel = locale === 'zh-CN' ? '中' : 'EN';
  const nextLocaleLabel = locale === 'zh-CN' ? 'EN' : '中';
  const engineLabel = engine === 'macos' ? 'On-device' : engine === 'web' ? 'Browser' : 'Unavailable';

  const tooltip = !supported
    ? 'Voice input is not available in this environment.'
    : handsFree
      ? `Live voice is on · ${listening ? 'listening' : 'resuming'} (${engineLabel})`
      : listening
        ? `Listening · click to stop (${engineLabel})`
        : `Voice input · ${engineLabel} (click or press to start)`;

  return (
    <div className={`zf-voice-root${className ? ` ${className}` : ''}`}>
      <div
        className={`zf-voice-shell${listening ? ' is-listening' : ''}${handsFree ? ' is-handsfree' : ''}${!supported ? ' is-unsupported' : ''}`}
        onMouseEnter={() => setHovered(true)}
        onMouseLeave={() => setHovered(false)}
      >
        <button
          type="button"
          className="zf-voice-btn"
          onClick={toggle}
          disabled={!supported}
          aria-pressed={listening}
          aria-label={listening ? 'Stop voice input' : 'Start voice input'}
          title={tooltip}
        >
          {listening ? (
            <span className="zf-voice-wave" aria-hidden="true">
              {bars.map((bar) => (
                <span
                  key={bar.key}
                  className="zf-voice-bar"
                  style={{ transform: `scaleY(${bar.scale.toFixed(3)})` }}
                />
              ))}
            </span>
          ) : (
            <Mic size={16} strokeWidth={2} aria-hidden="true" />
          )}
        </button>

        <button
          type="button"
          className={`zf-voice-handsfree${handsFree ? ' is-on' : ''}`}
          onClick={toggleHandsFree}
          disabled={!supported}
          aria-pressed={handsFree}
          aria-label="Toggle hands-free live voice"
          title="Hands-Free Live Voice (⌥Space) · auto-sends after 1.5s pause"
        >
          <Radio size={13} strokeWidth={2.1} aria-hidden="true" />
        </button>

        {!hideLocaleToggle && supported ? (
          <button
            type="button"
            className="zf-voice-locale"
            onClick={cycleLocale}
            aria-label={`Switch voice language to ${nextLocaleLabel}`}
            title={`Voice language: ${localeLabel} · click for ${nextLocaleLabel}`}
          >
            {localeLabel}
          </button>
        ) : null}

        {(hovered || listening) && supported ? (
          <span className="zf-voice-tip" role="tooltip">
            {handsFree
              ? `Live · ${listening ? 'listening' : 'resuming'}`
              : listening
                ? 'Listening… click to stop'
                : engineLabel}
            {listening || handsFree ? '' : ` · ${localeLabel}`}
          </span>
        ) : null}
      </div>

      {showError && error ? (
        <span className="zf-voice-error" role="alert" title={error}>
          {error}
        </span>
      ) : null}
    </div>
  );
}

export default VoiceButton;
