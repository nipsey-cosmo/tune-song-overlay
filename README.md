# Tune

A small Windows app that listens to the sound from the apps you choose and shows the song name in the bottom-right corner when it recognises one, over films, series and YouTube.

**Status:** early development (M0 of 6). Nothing is captured yet. See [`docs/DESIGN.md`](docs/DESIGN.md) for the spec and milestones.

## Privacy

- Speaker output of the apps you select only. Tune never opens a microphone.
- Music detection runs on your machine. Only an audio fingerprint goes to the recognition service, never raw audio.
- A small ring in the corner is visible whenever Tune is listening.

## Develop

Needs Windows 10 (recent) or 11, Rust (MSVC toolchain), Node LTS and the Visual Studio C++ Build Tools.

```bash
npm install
npm run tauri dev
```

## Licence

GPL-3.0. Shazam signature code is adapted from [SongRec](https://github.com/marin-m/SongRec).
