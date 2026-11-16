import { useCallback, useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import type { Song } from "./App";

/** How loud a clip plays, from 0 to 1. The knob for a clip that is too loud on a real PC. */
const PREVIEW_VOLUME = 0.7;

export type Preview = ReturnType<typeof usePreview>;

/**
 * Plays Apple's free clip of a song, so the user can check a match (DESIGN.md §3.4).
 * The window has one audio element: one clip at a time. A clip stops, it does not pause.
 * `shown` is the songs on the screen. The clip stops when its row leaves them: a different
 * tab, a search, a remove.
 */
export function usePreview(shown: Song[]) {
  const [audio] = useState(() => new Audio());
  // The key of the song that plays.
  const [playing, setPlaying] = useState<string | null>(null);
  // Songs whose clip did not load. They have no control until the window loads again.
  const [broken, setBroken] = useState<ReadonlySet<string>>(new Set());

  const stop = useCallback(() => {
    audio.pause();
    setPlaying(null);
  }, [audio]);

  useEffect(() => {
    audio.onended = stop;
    audio.onerror = () => {
      if (playing) setBroken((keys) => new Set(keys).add(playing));
      stop();
    };
  }, [audio, playing, stop]);

  useEffect(() => {
    // No sound from a window that the user can't see. A close only hides the window, and
    // the page stays "visible" then, so Rust sends `app-hidden`.
    const hide = () => document.hidden && stop();
    document.addEventListener("visibilitychange", hide);
    const hidden = listen("app-hidden", stop);
    return () => {
      document.removeEventListener("visibilitychange", hide);
      void hidden.then((unlisten) => unlisten());
      audio.pause();
    };
  }, [audio, stop]);

  const visible = shown.some((song) => song.key === playing);
  useEffect(() => {
    if (!visible) stop();
  }, [visible, stop]);

  const toggle = (song: Song) => {
    if (song.key === playing || !song.preview) return stop();
    audio.src = song.preview;
    audio.volume = PREVIEW_VOLUME;
    setPlaying(song.key);
    // A clip that can't load gives an `error` event. This promise also fails when a click
    // stops the clip before it starts, which is no fault. If nothing plays after a
    // failure, the control goes back to idle.
    audio.play().catch(() => {
      if (audio.paused) setPlaying((key) => (key === song.key ? null : key));
    });
  };

  /** How far the clip is, from 0 to 1. */
  const progress = useCallback(() => audio.currentTime / audio.duration || 0, [audio]);

  return { playing, broken, toggle, progress };
}
