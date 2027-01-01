# Sonarpad on Linux

The upstream application is a native Win32 GUI (~160k lines of Rust in
`src/main.rs` + `src/app_windows/`). This fork adds a Linux build without
breaking Windows:

- Windows-only crates (`windows`, `winapi`, `webview2`, `pdfium-render`,
  `curl`, `rodio`, `cpal`) are now `cfg(windows)` dependencies.
- `build.rs` only emits MSVC static-lib links / DLL copying on Windows;
  on Linux it generates FFmpeg bindings from `FFMPEG_DIR` (default `/usr`).
- `keyring` gained the `linux-native-sync-persistent` backend.
- New binary **`sonarpad-linux`** (`src/bin/sonarpad-linux/main.rs`): an
  accessible terminal edition (plain stdin/stdout, works with Orca).
  It reads `.txt/.md` (UTF-8/UTF-16/Windows-1252), `.docx`, `.odt`,
  `.epub`, `.html`, and edits text files line by line.

## Build

```sh
# Debian/Ubuntu build deps for the full dependency graph:
sudo apt install build-essential pkg-config libssl-dev libdbus-1-dev ffmpeg
cargo build --release --bin sonarpad-linux
./target/release/sonarpad-linux --help
```

## Debian package (.deb)

Supported target: **Ubuntu 24.04 / glibc 2.39 or newer** (the package
declares `libc6 (>= 2.39)`; older distros will refuse it instead of
installing a binary that cannot start).

CI (`.github/workflows/linux.yml`) builds the `.deb` on pushes to
`master`, pull requests, manual dispatch and `linux-v<version>` tags,
installs it in a clean Ubuntu 24.04 container as a smoke test. The
`.deb` is not uploaded as an artifact or published as a release: the
upstream `LICENSE` prohibits redistribution of derivative binaries
without the author's prior written permission, so distribution needs
that authorization first; build it locally as below.

Build it locally the same way:

```sh
cargo build --locked --release --bin sonarpad-linux
packaging/linux/build-deb.sh        # writes dist/sonarpad_<version>-1_<arch>.deb
(cd dist && sha256sum -c ./*.deb.sha256)
sudo apt install ./dist/sonarpad_*.deb
sonarpad-linux --version
```

## Audio description with OpenRouter

Alongside the existing providers (Sonarpad AI service with Gemini/Qwen, or a
personal Gemini key — see `src/audio_description.rs`), this fork adds
**OpenRouter** as a bring-your-own-key provider. No key is embedded.

```sh
export OPENROUTER_API_KEY=sk-or-...   # free key: https://openrouter.ai/keys
sonarpad-linux models                 # live list of free video + TTS models
sonarpad-linux ad film.mp4 -o film-ad.mp4
```

Pipeline (same shape as the Gemini pipeline): ffmpeg splits the film into
chunks (default 60 s) → a free **video model** watches each chunk and writes
description text → a free **TTS model** (`POST /api/v1/audio/speech`)
synthesizes narration → ffmpeg delays each clip to its chunk start and mixes
it over the original audio (ducked to 35%). The description script is saved
next to the output as `<output>.ad.txt`.

Model selection (`--model` / `--tts-model`); `models` refreshes the list from
`GET /api/v1/models` filtering `:free` + video input / speech output, with a
built-in fallback verified 2027-01-01:

- Video: `nvidia/nemotron-3.5-super-vl:free`,
  `nvidia/nemotron-3-nano-omni-30b-a3b-reasoning:free` (also hears audio),
  `google/gemma-4-26b-a4b-it:free`, `google/gemma-4-31b-it:free` (default).
- TTS: `fish-audio/s3-pro:free` (default), `fish-audio/s2.1-pro-free:free`,
  `heygen/heygen-voice-1-turbo:free`.

A 2-hour film at 60 s/chunk is ~120 describe + ~120 TTS requests. The free
tier is 50 requests/day and 20/minute (1,000/day only after buying at least
US$ 10 of credits), so a full film may span several days on the free tier or
need longer chunks; 429 responses are retried with backoff and the script is
checkpointed after every chunk (script only; narration audio is not resumed yet, so a late failure re-describes from the start). Chunk size is capped at 50 MB per request.

## Known gaps / roadmap

- No Linux GUI yet: the Win32 interface (`src/app_windows/`) is not ported.
  Next step is a GTK4 front-end reusing the portable modules; the terminal
  edition is the accessible foundation.
- The Windows GUI does not expose OpenRouter yet; the provider currently
  lives in the Linux binary. Wiring it into
  `src/app_windows/audio_description_window.rs` (provider combo + settings)
  is the follow-up.
- EPUB reading uses sorted chapter filenames, not OPF spine order.
- Editing is text-only; `.docx/.odt/.epub` are read-only (`cat`); PDF reading is not implemented yet.
- Audiobook/TTS engines tied to SAPI/WASAPI/BASS remain Windows-only.
