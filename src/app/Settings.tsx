import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { Save, Settings } from "./App";

const CORNERS = [
  ["bottom-right", "Bottom right"],
  ["bottom-left", "Bottom left"],
  ["top-right", "Top right"],
  ["top-left", "Top left"],
] as const;

/** ponytail: the hotkeys are fixed. A key-capture field and a new registration if one
 * of them is in the way of a different app. */
const HOTKEYS = [
  ["I", "Identify the song now"],
  ["H", "Heart the last song"],
  ["M", "Pause or resume"],
];

export function SettingsTab({ settings, save }: { settings: Settings; save: Save }) {
  // The path of the CSV file, or why the export failed.
  const [exported, setExported] = useState("");

  return (
    <div className="settings">
      <label className="field">
        <span>
          Card time<small>How long a song card stays</small>
        </span>
        <input
          type="range"
          min={2}
          max={15}
          value={settings.card_secs}
          onChange={(e) => save({ card_secs: +e.target.value })}
        />
        <output>{settings.card_secs} s</output>
      </label>
      <label className="field">
        <span>
          Corner<small>Where the indicator and the card sit</small>
        </span>
        <select
          value={settings.corner}
          onChange={(e) => save({ corner: e.target.value as Settings["corner"] })}
        >
          {CORNERS.map(([id, label]) => (
            <option key={id} value={id}>
              {label}
            </option>
          ))}
        </select>
      </label>
      <label className="field">
        <span>
          Sensitivity<small>Higher finds quiet music, but can take other sound for music</small>
        </span>
        <input
          type="range"
          min={0.2}
          max={0.8}
          step={0.05}
          value={settings.sensitivity}
          onChange={(e) => save({ sensitivity: +e.target.value })}
        />
        <output>{Math.round(settings.sensitivity * 100)}%</output>
      </label>
      <div className="field">
        <span>Hotkeys</span>
        <ul className="hotkeys">
          {HOTKEYS.map(([key, text]) => (
            <li key={key}>
              <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>{key}</kbd> {text}
            </li>
          ))}
        </ul>
      </div>
      <div className="field">
        <span>
          History<small>{exported || "All songs, as a file for a spreadsheet"}</small>
        </span>
        <button
          className="btn"
          onClick={() =>
            void invoke<string>("export_csv").then(
              (path) => setExported(`Saved: ${path}`),
              (error) => setExported(`Export failed: ${error}`),
            )
          }
        >
          Export to CSV
        </button>
      </div>
    </div>
  );
}
