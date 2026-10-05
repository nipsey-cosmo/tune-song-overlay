# CLAUDE.md: Tune (`tune-song-overlay`)

Tune is a Windows desktop app (Tauri v2 + Rust + React/TS) that captures audio from **selected apps only**, detects music locally, identifies songs, and shows a discreet card in the bottom-right corner over whatever the user is watching.

**Read `docs/DESIGN.md` before starting any task.** It is the spec. `docs/mockup.html` is the visual reference for the overlay and app window. Match it.

## How we work

- **One milestone at a time** (M0 → M6 in `docs/DESIGN.md` §9). Finish the milestone, then stop and tell the user exactly what to test manually on Windows, and what the "done when" check is. Don't start the next milestone until the user confirms.
- Before writing code for a milestone, post a short plan (files you'll touch, crates you'll add) and wait for a go-ahead if anything differs from the design doc.
- If the design doc is wrong or a decision is needed (e.g. `windows` vs `wasapi` crate in M1), say so, propose an option, and update `docs/DESIGN.md` once agreed. Keep the doc in sync with reality.
- Prefer small, reviewable commits with clear messages.

## Hard constraints (never break these)

1. **No microphone.** Never open an input/capture endpoint device. Only WASAPI *process loopback* of selected apps' output.
2. **Only selected apps.** Never fall back to whole-system loopback.
3. **No raw audio leaves the machine.** Only fingerprints are sent to recognition services.
4. **No audio on disk** in release builds. A debug WAV dump must be behind `#[cfg(debug_assertions)]`.
5. **Indicator visible whenever capture is running.** If capture is paused or stopped, the indicator is hidden.
6. **The overlay must never take focus.** It uses `WS_EX_NOACTIVATE` and is non-focusable. Anything that could activate the overlay window is a bug.
7. **Windows only.** Don't write macOS or Linux code. Keep platform code behind the `AudioSource` trait.
8. **No API keys, accounts or paid services.** Recognition uses Shazam via the SongRec approach. Don't add other recognition providers without asking.

## Stack and conventions

- **Rust:** stable, MSVC toolchain. `cargo fmt` and `cargo clippy -- -D warnings` must pass. Use `thiserror` for library errors and `anyhow` at the edges. No `unwrap()` outside tests, except for truly impossible cases (add a comment).
- Audio threads must never block: no locks, allocation or I/O in capture callbacks. Use the lock-free ring buffer.
- **Frontend:** React + TypeScript `strict`, Vite. Keep it plain (CSS modules or plain CSS with tokens from the mockup). No UI framework unless agreed.
- Tauri: commands in `commands.rs`, events named in kebab-case (`state-changed`, `track-identified`, `songs-changed`).
- **Dependencies:** don't add a crate or npm package without a one-line reason in the plan. Prefer well-maintained, widely used ones.
- **Licence:** GPL-3.0. Shazam signature code adapted from SongRec lives in `src-tauri/src/recognise/shazam/` with a header crediting https://github.com/marin-m/SongRec.
- Tests: unit tests for pure logic (engine state machine, dedupe/backoff, DB upsert, search/sort queries, resampler). Hardware and UI behaviour are verified manually by the user.

## Environment setup (M0, step 0)

The user is on Windows 11. Check each item and install anything missing with `winget`, then verify:

| Need | Check | Install |
|---|---|---|
| Visual Studio C++ Build Tools | `where cl` from a dev shell, or `vswhere` | `winget install Microsoft.VisualStudio.2022.BuildTools --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"` |
| Rust (MSVC) | `rustc -V`, `cargo -V` | `winget install Rustlang.Rustup`, then `rustup default stable-msvc` |
| Node LTS | `node -v`, `npm -v` | `winget install OpenJS.NodeJS.LTS` |
| WebView2 | Preinstalled on Windows 11 | — |

Notes:
- The Build Tools install shows a Windows admin (UAC) prompt. Tell the user to approve it.
- After installing Rust or Node, the new commands may not be found until the terminal or session restarts. If that happens, tell the user to restart and continue.
- Use the npm-based Tauri CLI (`@tauri-apps/cli` as a dev dependency). Dev: `npm run tauri dev`. Build: `npm run tauri build`.

## Useful commands

```bash
npm install
npm run tauri dev          # run the app
npm run tauri build        # NSIS installer
cd src-tauri && cargo test
cd src-tauri && cargo test -- --ignored --nocapture   # hardware tests: real capture, plays two quiet tones (needs Python)
# Network test: one real Shazam request. The file is raw 16 kHz mono f32 samples
# (ffmpeg -i song.mp3 -ar 16000 -ac 1 -f f32le song.pcm). Skipped if TUNE_TEST_PCM is not set.
cd src-tauri && TUNE_TEST_PCM=/path/to/song.pcm cargo test shazam -- --ignored --nocapture
# Classifier check on the same file, with no network: the song must score as music.
cd src-tauri && TUNE_TEST_PCM=/path/to/song.pcm cargo test classify -- --ignored --nocapture
cd src-tauri && cargo clippy -- -D warnings
```
