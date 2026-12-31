# ear

many text sources, one output bus: your ears.

A summing buss takes many input channels and mixes them down to one output.
ear does that for text on Aegix Linux: highlight it, pipe it, point at a
PDF or a URL — it comes out as speech, with pause/skip/speed/resume, powered
by local neural TTS.

Built ear-first: for brains (like the author's dyslexic one) where listening
is the native bandwidth and eye-reading is the tax.

## Install

```sh
make install        # builds release binary into ~/.local/bin
ear-cli setup       # builds the kokoro venv, fetches models + piper voice
ear-cli doctor      # verifies mpv, pdftotext, ffmpeg, piper, kokoro
```

External deps: `mpv`, `poppler` (pdftotext), `ffmpeg`, `piper`, `python3`.

## Use

```sh
ear-cli notes.md book.pdf          # files -> speech (one session)
ear-cli https://example.com/post   # reader-mode article -> speech
man rsync | ear-cli                # pipe anything
ear-cli sel                        # speak the X11 selection (bind to MOD+e)
ear-cli toggle                     # play/pause
ear-cli next                       # skip a paragraph (also: prev)
ear-cli speed 1.4
ear-cli stop                       # stop + save resume point
ear-cli resume
ear-cli add longbook.pdf           # render to listen-later shelf (background)
ear-cli ls && ear-cli play 1
ear-cli rm 2                       # remove shelf item 2 (audio + sidecar)
ear-cli pull framework             # list a housemate's shelf over ssh
ear-cli pull framework 1 3         # fetch items 1 and 3 (ogg + reader sidecar)
ear-cli ship                       # publish shelf as a private podcast feed
ear                                # open the desk GUI
ear-cli status --short             # dwmblocks-friendly one-liner
```

Short texts speak instantly via piper; long ones use kokoro (`bm_lewis` —
the timbeach.com blog voice). Force with `--fast` / `--rich`.

## How it works

No daemon. mpv runs `--idle` behind an IPC socket; ear cleans your text,
chunks it into paragraphs, synthesizes each paragraph to a wav, and appends
them to mpv's playlist while you're already listening. Paragraph skip is
just mpv's playlist-next. Everything lives in `~/.local/share/ear/`.

## the desk (`ear`)

`ear` opens the GUI — the mixing desk in front of the pipeline. (The CLI is `ear-cli`; `ear-cli desk` also opens it.) One window:
player bar (transport, speed, volume), library (in-flight renders with
progress, shelf with per-item resume, session resume points), a **reader that
highlights the paragraph being spoken** (click any paragraph to jump there),
and capture surfaces (paste text, URL/path field, drag-and-drop files).
Reader text renders in Atkinson Hyperlegible; toggle with `Aa`.

Shelf items rendered by v0.2+ carry a timings sidecar (`<slug>.json`) so the
reader works on them forever; chunk wavs are cleaned up after encode.

## Config (optional)

`~/.config/ear/config.toml`:

```toml
threshold_chars = 1500
piper_voice = "en_GB-alan-medium"
kokoro_voice = "bm_lewis"
default_speed = 1.0
max_sessions = 20
continue_days = 7      # untouched items leave Continue after this many days; 0 is never
speech_gain_db = 0.0   # added to the standard speech level (-16 LUFS); above 0 is louder
```

See `docs/aegix-integration.md` for dwm keybindings and a dwmblocks block.

MIT.

## Credits

Reader typeface: [Atkinson Hyperlegible](https://www.brailleinstitute.org/freefont/)
(Braille Institute, SIL Open Font License — see `ear-desk/assets/OFL.txt`),
embedded in the desk binary. TTS engines: [Piper](https://github.com/rhasspy/piper)
and [Kokoro](https://github.com/thewh1teagle/kokoro-onnx). Playback: mpv.

## Troubleshooting

**Build fails with "no default toolchain" (rustup users):** the AUR package
needs a working `cargo`. If you use rustup rather than the `rust` package,
run `rustup default stable` once, then rebuild.
