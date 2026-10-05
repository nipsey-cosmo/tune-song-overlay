import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

// Rust hides the whole window while paused.
type State = "listening" | "music" | "identifying" | "paused";
type Track = { key: string; title: string; artist: string; favourite: boolean };
/** The settings that the overlay uses (DESIGN.md §3.6). */
type Settings = { card_secs: number; corner: string };

const LABELS: Record<State, string> = {
  listening: "Tune is listening",
  music: "Music detected",
  identifying: "Identifying song",
  paused: "Tune is paused",
};

export function Overlay() {
  const [state, setState] = useState<State>("listening");
  const [track, setTrack] = useState<Track | null>(null);
  const [favourite, setFavourite] = useState(false);
  const [shown, setShown] = useState(false);
  const [hover, setHover] = useState(false);
  const [pop, setPop] = useState(false);
  const [corner, setCorner] = useState("bottom-right");
  const card = useRef<HTMLDivElement>(null);
  const bar = useRef<HTMLElement>(null);
  // The timer reads these on each frame, so a change doesn't restart it.
  const hovering = useRef(false);
  // How long the card stays, in ms. The time doesn't run while hovered.
  const hold = useRef(6000);

  useEffect(() => {
    const use = (settings: Settings) => {
      hold.current = settings.card_secs * 1000;
      setCorner(settings.corner);
      // The CSS puts the indicator and the card in this corner.
      document.documentElement.dataset.corner = settings.corner;
    };
    void invoke<Settings>("get_settings").then(use);
    const listeners = [
      listen<Settings>("settings-changed", (e) => use(e.payload)),
      listen<State>("state-changed", (e) => {
        setState(e.payload);
        if (e.payload === "paused") setShown(false);
      }),
      listen<Track>("track-identified", (e) => {
        setTrack(e.payload);
        setFavourite(e.payload.favourite);
        setShown(true);
      }),
      // The window is click-through unless the cursor is over the card, so the webview
      // gets no reliable mouseleave. Rust watches the cursor and tells us.
      listen<boolean>("card-hover", (e) => {
        hovering.current = e.payload;
        setHover(e.payload);
      }),
    ];
    return () => listeners.forEach((l) => void l.then((unlisten) => unlisten()));
  }, []);

  // Tell Rust where the card is, so it can make that box take clicks.
  useEffect(() => {
    const el = card.current;
    const box = el?.parentElement?.getBoundingClientRect();
    let rect = null;
    if (shown && el && box) {
      // The card's box at full size: it grows from the corner of its parent.
      const left = corner.endsWith("left") ? box.left : box.right - el.offsetWidth;
      const top = corner.startsWith("top") ? box.top : box.bottom - el.offsetHeight;
      rect = [left, top, left + el.offsetWidth, top + el.offsetHeight];
    }
    void invoke("set_card_rect", { rect });
  }, [shown, track, corner]);

  // The countdown. A new track starts it again.
  useEffect(() => {
    if (!shown) return;
    const total = hold.current;
    let remain = total;
    let last = 0;
    let frame = requestAnimationFrame(function tick(now) {
      if (last && !hovering.current) remain -= now - last;
      last = now;
      if (bar.current) bar.current.style.transform = `scaleX(${Math.max(0, remain / total)})`;
      if (remain <= 0) setShown(false);
      else frame = requestAnimationFrame(tick);
    });
    return () => cancelAnimationFrame(frame);
  }, [shown, track]);

  async function toggle() {
    if (!track) return;
    setFavourite(await invoke<boolean>("toggle_favourite", { key: track.key }));
    setPop(true);
    setTimeout(() => setPop(false), 160);
  }

  return (
    <>
      <div
        className={`dot${shown || state === "paused" ? " hide" : ""}`}
        data-s={state}
        role="img"
        aria-label={LABELS[state]}
      />
      {/* The whole card is the heart's click target (DESIGN.md §3.2). */}
      <div
        className={`card${shown ? " show" : ""}${hover ? " hover" : ""}`}
        ref={card}
        aria-live="polite"
        onClick={toggle}
      >
        <div className="text">
          <div className="t">{track?.title}</div>
          <div className="a">{track?.artist}</div>
        </div>
        <button
          className={`heart${pop ? " pop" : ""}`}
          aria-pressed={favourite}
          aria-label={favourite ? "Remove from Favourites" : "Add to Favourites"}
        >
          <svg viewBox="0 0 24 24">
            <path d="M12 20.5s-7.3-4.5-9.3-8.9C1.3 8.4 3.2 4.6 6.9 4.6c2.1 0 3.6 1.1 5.1 2.9 1.5-1.8 3-2.9 5.1-2.9 3.7 0 5.6 3.8 4.2 7-2 4.4-9.3 8.9-9.3 8.9z" />
          </svg>
        </button>
        <div className="bar">
          <i ref={bar} />
        </div>
      </div>
    </>
  );
}
