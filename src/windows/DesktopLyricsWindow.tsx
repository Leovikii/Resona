import { useEffect, useMemo, useRef, useState } from "react";
import type { CSSProperties, PointerEvent, ReactNode } from "react";
import { useTranslation } from "react-i18next";

import { useDesktopLyricsNowPlaying } from "../features/lyrics/useDesktopLyricsNowPlaying";
import { useDesktopLyricsLayout } from "../features/lyrics/useDesktopLyricsLayout";
import {
  desktopLyricsLineTiming,
  desktopLyricsPlaybackNeedsResync,
  type DesktopLyricsLineTiming,
  type DesktopLyricsPlaybackObservation,
} from "../features/lyrics/desktopLyricsTiming";
import { useDesktopLyricsWindow } from "../features/lyrics/useDesktopLyricsWindow";
import { usePreferences } from "../app/preferences";
import {
  invokeTauri,
  isTauriRuntime,
  startCurrentWindowResize,
  listenDesktopLyricsPointer,
} from "../shared/bridge/tauri";
import { fileNameFromPath } from "../shared/utils/format";
import {
  GripVertical,
  Lock,
  Pause,
  Play,
  Settings,
  SkipBack,
  SkipForward,
  Unlock,
  X,
} from "lucide-react";

export default function DesktopLyricsWindow() {
  const { t } = useTranslation();
  const { desktopLyrics: preferences, setDesktopLyrics } = usePreferences();
  const { error, initialized, lyrics, playback, runPlayback } = useDesktopLyricsNowPlaying();
  const desktopLyrics = useDesktopLyricsWindow();
  const [pointerInside, setPointerInside] = useState(false);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    const stop = listenDesktopLyricsPointer(setPointerInside).catch((error) => {
      console.error("Unable to listen for lyrics pointer changes", error);
      return () => {};
    });
    return () => { void stop.then((unlisten) => unlisten()); };
  }, []);

  useEffect(() => {
    if (desktopLyrics.snapshot.locked) setPointerInside(false);
  }, [desktopLyrics.snapshot.locked]);

  useEffect(() => {
    document.documentElement.dataset.window = "desktop-lyrics";
    document.title = t("desktopLyrics.title");
    return () => {
      delete document.documentElement.dataset.window;
    };
  }, [t]);

  useEffect(() => {
    if (!initialized || !isTauriRuntime()) return;
    let cancelled = false;
    const ready = () => {
      if (cancelled) return;
      void invokeTauri("desktop_lyrics_window_ready").catch((readyError) => {
        console.error("Unable to show the prepared desktop lyrics window", readyError);
      });
    };
    // Hidden WebKitGTK surfaces suspend animation frames until they are mapped.
    const timer = desktopLyrics.snapshot.layerShell ? window.setTimeout(ready, 0) : null;
    if (timer === null) requestAnimationFrame(() => requestAnimationFrame(ready));
    return () => {
      cancelled = true;
      if (timer !== null) window.clearTimeout(timer);
    };
  }, [initialized, desktopLyrics.snapshot.layerShell]);

  const display = useMemo(() => {
    if (!initialized) return { current: "", next: "" };
    if (error) return { current: t("desktopLyrics.unavailable"), next: "" };
    if (lyrics.audioPath !== playback.path || (lyrics.status === "idle" && playback.path)) {
      return { current: t("desktopLyrics.loading"), next: "" };
    }
    if (lyrics.status === "failed") {
      return { current: t("lyrics.failed"), next: "" };
    }
    if (lyrics.status === "empty") {
      return { current: t("lyrics.empty"), next: "" };
    }
    const lines = lyrics.document?.lines ?? [];
    if (lyrics.status !== "ready" || lines.length === 0) {
      return { current: t("playback.noLyrics"), next: fileNameFromPath(playback.path) };
    }
    const index = lyrics.activeLineIndex;
    if (index === null) {
      return { current: "\u00a0", next: "\u00a0" };
    }
    return {
      current: lines[index]?.text || "\u00a0",
      next: lines[index + 1]?.text ?? "",
    };
  }, [error, initialized, lyrics, playback.path, t]);

  const preview = !isTauriRuntime();
  const previewParameters = preview ? new URLSearchParams(window.location.search) : null;
  const previewFontSize = previewParameters
    ? normalizedPreviewNumber(previewParameters.get("fontSize"), 16, 64)
    : null;
  const previewWidth = previewParameters
    ? normalizedPreviewNumber(previewParameters.get("lyricsWidth"), 320, 1600)
    : null;
  const fontSize = previewFontSize ?? preferences.fontSize;
  const lineKey = `${lyrics.revision}-${lyrics.activeLineIndex}`;
  const layout = useDesktopLyricsLayout(display.current, fontSize, lineKey);
  const activeLineTiming = useStableDesktopLyricsTiming({
    identity: `${playback.path ?? ""}\0${lyrics.revision}\0${lyrics.activeLineIndex ?? ""}\0${layout.mode}\0${layout.marqueeDistance}`,
    lines: lyrics.document?.lines ?? [],
    activeLineIndex: lyrics.activeLineIndex,
    positionMs: playback.positionMs,
    durationMs: playback.durationMs,
    status: playback.status,
  });

  const gestureRef = useRef<{ kind: "move" | "east" | "west"; pending: Promise<unknown>; busy: boolean } | null>(null);
  const beginGesture = (event: PointerEvent<HTMLElement>, kind: "move" | "east" | "west") => {
    event.preventDefault();
    event.stopPropagation();
    if (!isTauriRuntime() || desktopLyrics.snapshot.locked) return;
    event.currentTarget.setPointerCapture(event.pointerId);
    const pending = invokeTauri("desktop_lyrics_pointer", { phase: "begin", kind, x: event.clientX, y: event.clientY });
    gestureRef.current = { kind, pending, busy: false };
    void pending.catch((error) => console.error("Unable to start lyrics gesture", error));
  };
  const updateGesture = (event: PointerEvent<HTMLElement>) => {
    const gesture = gestureRef.current;
    if (!gesture || gesture.busy) return;
    gesture.busy = true;
    const { clientX: x, clientY: y } = event;
    gesture.pending = gesture.pending.then(() => invokeTauri("desktop_lyrics_pointer", {
      phase: "update", kind: gesture.kind, x, y,
    })).catch((error) => console.error("Unable to move lyrics surface", error)).finally(() => {
      requestAnimationFrame(() => { gesture.busy = false; });
    });
  };
  const endGesture = () => {
    const gesture = gestureRef.current;
    gestureRef.current = null;
    if (gesture) void gesture.pending.then(() => invokeTauri("desktop_lyrics_pointer", {
      phase: "end", kind: gesture.kind, x: 0, y: 0,
    })).catch((error) => console.error("Unable to finish lyrics gesture", error));
  };
  const startDragging = (event: PointerEvent<HTMLElement>) => {
    if (event.button !== 0 || !isTauriRuntime()) return;
    if (desktopLyrics.snapshot.layerShell) { beginGesture(event, "move"); return; }
    event.preventDefault();
    void invokeTauri("start_desktop_lyrics_drag");
  };

  const currentId = playback.currentItemId ?? playback.queue[0]?.id;
  const hasTrack = currentId !== undefined && playback.path !== null;
  const canSkip = playback.status === "playing" || playback.status === "paused";
  const playLabel = playback.status === "playing"
    ? t("playback.pause")
    : playback.status === "paused"
      ? t("playback.resume")
      : t("playback.play");
  const runSettings = () => {
    if (isTauriRuntime()) void invokeTauri("open_main_settings");
  };
  const stopControlDrag = (event: PointerEvent<HTMLDivElement>) => event.stopPropagation();
  const startResizing = (direction: "East" | "West") => (event: PointerEvent<HTMLButtonElement>) => {
    event.preventDefault();
    event.stopPropagation();
    if (desktopLyrics.snapshot.layerShell) { beginGesture(event, direction === "East" ? "east" : "west"); return; }
    if (isTauriRuntime() && !desktopLyrics.snapshot.locked) {
      void startCurrentWindowResize(direction).catch((resizeError) => {
        console.error("Unable to resize the desktop lyrics window", resizeError);
      });
    }
  };
  const style = {
    "--desktop-lyrics-font-size": `${fontSize}px`,
    "--desktop-lyrics-color": preferences.color,
    "--desktop-lyrics-text-opacity": preferences.textOpacity / 100,
    "--desktop-lyrics-background-opacity": preferences.backgroundOpacity / 100,
    "--desktop-lyrics-marquee-distance": `${layout.marqueeDistance}px`,
    "--desktop-lyrics-marquee-duration": `${activeLineTiming?.durationMs ?? layout.marqueeDurationSeconds * 1_000}ms`,
    "--desktop-lyrics-marquee-delay": `${activeLineTiming?.delayMs ?? 0}ms`,
    "--desktop-lyrics-marquee-play-state": playback.status === "playing" ? "running" : "paused",
    ...(previewWidth ? { width: `${previewWidth}px` } : {}),
  } as CSSProperties;

  return (
    <main
      aria-label={t("desktopLyrics.region")}
      className="desktop-lyrics-window"
      data-locked={desktopLyrics.snapshot.locked || undefined}
      data-interacting={pointerInside && !desktopLyrics.snapshot.locked || undefined}
      data-ready={initialized || undefined}
      data-testid="desktop-lyrics-window"
      onPointerDown={startDragging}
      onPointerEnter={() => setPointerInside(true)}
      onPointerLeave={() => setPointerInside(false)}
      onPointerMove={updateGesture}
      onPointerUp={endGesture}
      onPointerCancel={() => { setPointerInside(false); endGesture(); }}
      onLostPointerCapture={endGesture}
      style={style}
    >
      <div aria-hidden="true" className="desktop-lyrics-background" />
      <Hint label={t("desktopLyrics.resizeLeft")}><button
        aria-label={t("desktopLyrics.resizeLeft")}
        className="desktop-lyrics-resize-handle desktop-lyrics-resize-left"
        onPointerDown={startResizing("West")}
        type="button"
      >
        <GripVertical aria-hidden="true" size={14} />
      </button></Hint>
      <Hint label={t("desktopLyrics.resizeRight")}><button
        aria-label={t("desktopLyrics.resizeRight")}
        className="desktop-lyrics-resize-handle desktop-lyrics-resize-right"
        onPointerDown={startResizing("East")}
        type="button"
      >
        <GripVertical aria-hidden="true" size={14} />
      </button></Hint>
      <div className="desktop-lyrics-toolbar" onPointerDown={stopControlDrag}>
        <Hint label={fileNameFromPath(playback.path)}><div className="desktop-lyrics-toolbar-title">
          {fileNameFromPath(playback.path) || t("playback.noTrack")}
        </div></Hint>
        <div className="desktop-lyrics-toolbar-group desktop-lyrics-toolbar-center">
          <DesktopLyricsButton
            ariaLabel={t("playback.previous")}
            disabled={!canSkip || desktopLyrics.busy}
            onClick={() => void runPlayback("previous_playback")}
            title={t("playback.previous")}
          >
            <SkipBack size={15} />
          </DesktopLyricsButton>
          <DesktopLyricsButton
            ariaLabel={playLabel}
            disabled={!hasTrack || desktopLyrics.busy}
            onClick={() => {
              if (playback.status === "playing") void runPlayback("pause_playback");
              else if (playback.status === "paused") void runPlayback("resume_playback");
              else if (currentId !== undefined) void runPlayback("play_queue_item", { id: currentId });
            }}
            title={playLabel}
          >
            {playback.status === "playing" ? <Pause size={15} /> : <Play size={15} />}
          </DesktopLyricsButton>
          <DesktopLyricsButton
            ariaLabel={t("playback.next")}
            disabled={!canSkip || desktopLyrics.busy}
            onClick={() => void runPlayback("next_playback")}
            title={t("playback.next")}
          >
            <SkipForward size={15} />
          </DesktopLyricsButton>
        </div>
        <div className="desktop-lyrics-toolbar-group desktop-lyrics-toolbar-right">
          <DesktopLyricsButton ariaLabel={t("desktopLyrics.settings")} onClick={runSettings} title={t("desktopLyrics.settings")}>
            <Settings size={15} />
          </DesktopLyricsButton>
          <DesktopLyricsButton
            ariaLabel={desktopLyrics.snapshot.locked ? t("desktopLyrics.unlock") : t("desktopLyrics.lock")}
            disabled={desktopLyrics.busy || !desktopLyrics.snapshot.visible}
            onClick={() => void desktopLyrics.run(
              desktopLyrics.snapshot.locked
                ? "unlock_desktop_lyrics_window"
                : "lock_desktop_lyrics_window",
            )}
            title={desktopLyrics.snapshot.locked ? t("desktopLyrics.unlock") : t("desktopLyrics.lock")}
          >
            {desktopLyrics.snapshot.locked ? <Unlock size={15} /> : <Lock size={15} />}
          </DesktopLyricsButton>
          <DesktopLyricsButton
            ariaLabel={t("desktopLyrics.close")}
            onClick={() => {
              setDesktopLyrics({ enabled: false });
              void desktopLyrics.run("hide_desktop_lyrics_window");
            }}
            title={t("desktopLyrics.close")}
          >
            <X size={15} />
          </DesktopLyricsButton>
        </div>
      </div>
      <div
        className="desktop-lyrics-copy"
        data-layout-mode={layout.mode}
        key={lineKey}
        ref={layout.containerRef}
      >
        <div aria-hidden="true" className="desktop-lyrics-measure-clip">
          <div className="desktop-lyrics-measure-wrapped" ref={layout.wrappedMeasureRef}>
            {display.current}
          </div>
          <span className="desktop-lyrics-measure-nowrap" ref={layout.nowrapMeasureRef}>
            {display.current}
          </span>
        </div>
        <div className="desktop-lyrics-current-slot">
          <Hint label={display.current.trim()}><div
            aria-live="polite"
            className="desktop-lyrics-current"
          >
            {display.current}
          </div></Hint>
        </div>
        <div
          aria-hidden={layout.mode !== "single" || undefined}
          className="desktop-lyrics-next"
        >
          {display.next || "\u00a0"}
        </div>
      </div>
    </main>
  );
}

function useStableDesktopLyricsTiming({
  identity,
  lines,
  activeLineIndex,
  positionMs,
  durationMs,
  status,
}: {
  identity: string;
  lines: import("../shared/model/lyrics").LyricsLine[];
  activeLineIndex: number | null;
  positionMs: number;
  durationMs: number | null;
  status: string;
}): DesktopLyricsLineTiming | null {
  const stateRef = useRef<{
    identity: string;
    observation: DesktopLyricsPlaybackObservation;
    timing: DesktopLyricsLineTiming | null;
  } | null>(null);
  const observation = {
    observedAtMs: performance.now(),
    positionMs,
    status,
  };
  const previous = stateRef.current;
  const needsResync = previous === null
    || previous.identity !== identity
    || desktopLyricsPlaybackNeedsResync(previous.observation, observation);
  const timing = needsResync
    ? desktopLyricsLineTiming(lines, activeLineIndex, positionMs, durationMs)
    : previous.timing;
  stateRef.current = { identity, observation, timing };
  return timing;
}

function normalizedPreviewNumber(
  value: string | null,
  min: number,
  max: number,
): number | null {
  if (value === null) return null;
  const number = Number(value);
  return Number.isFinite(number) ? Math.min(max, Math.max(min, number)) : null;
}

function DesktopLyricsButton({
  ariaLabel,
  children,
  disabled,
  onClick,
  title,
}: {
  ariaLabel: string;
  children: ReactNode;
  disabled?: boolean;
  onClick: () => void;
  title: string;
}) {
  return (
    <Hint label={title}><button
      aria-label={ariaLabel}
      className="desktop-lyrics-button resona-active"
      disabled={disabled}
      onClick={onClick}
      type="button"
    >
      {children}
    </button></Hint>
  );
}
import { Hint } from "../shared/ui/Hint";
