import { useEffect, useRef, useState, type ReactNode } from "react";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import type { Song } from "./App";
import { appName, hue } from "./names";
import type { Preview } from "./usePreview";

const DAY = 864e5;

/** "Today", "Yesterday" or "Mon 5 Oct", and the time. */
function when(ms: number): [string, string] {
  const date = new Date(ms);
  const midnight = (d: Date) => new Date(d).setHours(0, 0, 0, 0);
  const days = Math.round((midnight(new Date()) - midnight(date)) / DAY);
  const time = date.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });
  if (days <= 0) return ["Today", time];
  if (days === 1) return ["Yesterday", time];
  return [
    date.toLocaleDateString("en-GB", { weekday: "short", day: "numeric", month: "short" }),
    time,
  ];
}

/** `text`, with each place that matches the search in a `<mark>`. */
function Mark({ text, query }: { text: string; query: string }) {
  const parts: ReactNode[] = [];
  const [lower, q] = [text.toLowerCase(), query.toLowerCase()];
  let at = 0;
  for (let i = q ? lower.indexOf(q) : -1; i >= 0; i = lower.indexOf(q, at)) {
    parts.push(text.slice(at, i), <mark key={i}>{text.slice(i, i + q.length)}</mark>);
    at = i + q.length;
  }
  return [...parts, text.slice(at)];
}

const HEART = (
  <svg viewBox="0 0 24 24">
    <path d="M12 20.5s-7.3-4.5-9.3-8.9C1.3 8.4 3.2 4.6 6.9 4.6c2.1 0 3.6 1.1 5.1 2.9 1.5-1.8 3-2.9 5.1-2.9 3.7 0 5.6 3.8 4.2 7-2 4.4-9.3 8.9-9.3 8.9z" />
  </svg>
);

const PLAY = (
  <svg className="glyph" viewBox="0 0 16 16" aria-hidden="true">
    <path d="M4 2.2v11.6a.6.6 0 0 0 .92.5l9-5.8a.6.6 0 0 0 0-1L4.92 1.7a.6.6 0 0 0-.92.5z" />
  </svg>
);
const STOP = (
  <svg className="glyph" viewBox="0 0 16 16" aria-hidden="true">
    <rect x="3" y="3" width="10" height="10" rx="1.6" />
  </svg>
);

/** The progress ring round the clip control. It reads the position each frame and writes
    it to its own circle, so the list does not render again while a clip plays. */
function Ring({ progress }: { progress: () => number }) {
  const bar = useRef<SVGCircleElement>(null);
  useEffect(() => {
    let frame = 0;
    const draw = () => {
      if (bar.current) bar.current.style.strokeDashoffset = String(1 - progress());
      frame = requestAnimationFrame(draw);
    };
    draw();
    return () => cancelAnimationFrame(frame);
  }, [progress]);
  const circle = { cx: 14, cy: 14, r: 12 };
  return (
    <svg className="ring" viewBox="0 0 28 28" aria-hidden="true">
      <circle className="track" {...circle} />
      <circle className="bar" ref={bar} {...circle} pathLength={1} strokeDasharray={1} />
    </svg>
  );
}

type Props = {
  songs: Song[];
  query: string;
  /** Show the first found time, not the last (the "First found" sort). */
  first: boolean;
  fresh: string | null;
  preview: Preview;
  empty: string;
};

export function SongList({ songs, query, first, fresh, preview, empty }: Props) {
  // The key of the song that the user asked to remove (right-click).
  const [removing, setRemoving] = useState<string | null>(null);

  if (!songs.length) return <div className="empty">{empty}</div>;
  return (
    <ul className="list">
      {songs.map((song) => {
        const [day, time] = when(first ? song.first_found_at : song.last_found_at);
        const h = hue(song.title + song.artist);
        const open = (site: string) =>
          void invoke("open_search", { site, query: `${song.artist} ${song.title}` });
        const plays = song.key === preview.playing;
        return (
          <li
            key={song.key}
            className={`row${song.key === fresh ? " new" : ""}${plays ? " playing" : ""}`}
            onContextMenu={(e) => {
              e.preventDefault();
              setRemoving(song.key);
            }}
          >
            <div
              className={`art${song.art ? " cover" : ""}`}
              style={{
                background: `linear-gradient(135deg,hsl(${h} 70% 58%),hsl(${(h + 70) % 360} 55% 32%))`,
              }}
            >
              {song.art && (
                <img
                  src={convertFileSrc(song.art)}
                  alt=""
                  loading="lazy"
                  onError={(e) => (e.currentTarget.hidden = true)}
                />
              )}
            </div>
            <div className="text">
              <div className="t">
                <Mark text={song.title} query={query} />
              </div>
              <div className="sub">
                <Mark text={song.artist} query={query} />
                {song.album && " · "}
                {song.album && <Mark text={song.album} query={query} />}
                {song.source_app && (
                  <span className="pill" title={song.source_app}>
                    <Mark text={appName(song.source_app)} query={query} />
                  </span>
                )}
              </div>
              <div className="links">
                <button onClick={() => open("spotify")}>Spotify</button>
                <button onClick={() => open("youtube")}>YouTube</button>
              </div>
            </div>
            <div className="when">
              <span className="wl">{first ? "First found" : "Last found"}</span>
              <b>{day}</b>
              {time}
              <span className="found">Found ×{song.times_found}</span>
            </div>
            <div className="acts">
              {song.preview && !preview.broken.has(song.key) ? (
                <button
                  className="play"
                  aria-pressed={plays}
                  aria-label={plays ? "Stop the clip" : `Play a clip of ${song.title}`}
                  onClick={() => preview.toggle(song)}
                >
                  {plays ? STOP : PLAY}
                  {plays && <Ring progress={preview.progress} />}
                </button>
              ) : (
                // A song with no clip: the empty place keeps the hearts in line.
                <span className="slot" />
              )}
              <button
                className="heart"
                aria-pressed={song.favourite}
                aria-label={song.favourite ? "Remove from Favourites" : "Add to Favourites"}
                onClick={() => void invoke("toggle_favourite", { key: song.key })}
              >
                {HEART}
              </button>
            </div>
            {removing === song.key && (
              <div className="confirm">
                <span>Remove “{song.title}” from your history?</span>
                <div className="btns">
                  <button className="btn" autoFocus onClick={() => setRemoving(null)}>
                    Cancel
                  </button>
                  <button
                    className="btn danger"
                    onClick={() => void invoke("remove_song", { key: song.key })}
                  >
                    Remove
                  </button>
                </div>
              </div>
            )}
          </li>
        );
      })}
    </ul>
  );
}
