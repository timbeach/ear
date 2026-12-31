# ear

many text sources, one output bus: your ears.

A summing buss takes many input channels and mixes them down to one output.
ear does that for text on Aegix Linux: highlight it, pipe it, point at a
PDF or a URL, and it comes out as speech, with pause/skip/speed/resume, powered
by local neural TTS.

Built ear-first: for brains (like the author's dyslexic one) where listening
is the native bandwidth and eye-reading is the tax.

## Install

```sh
make install        # builds release binary into ~/.local/bin
ear-cli setup       # builds the kokoro venv, fetches models + piper voice
ear-cli doctor      # verifies mpv, pdftotext, ffmpeg, piper, kokoro
```

External deps: `mpv`, `ffmpeg`, `python3`, and `poppler` (pdftotext) for PDFs.
`piper` is optional: without it, short texts use the kokoro voice as well.
Building needs Rust 1.89 or newer.

## Use

```sh
ear-cli notes.md book.pdf          # files -> speech (one session)
ear-cli https://example.com/post   # reader-mode article -> speech
man rsync | ear-cli                # pipe anything
ear-cli sel                        # speak the X11 selection (bind to MOD+e)
ear-cli clip                       # speak the clipboard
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

Short texts speak instantly via piper; long ones use kokoro (`bm_lewis`,
the timbeach.com blog voice). Force with `--fast` / `--rich`.

## How it works

No daemon. mpv runs `--idle` behind an IPC socket; ear cleans your text,
chunks it into paragraphs, synthesizes each paragraph to a wav, and appends
them to mpv's playlist while you're already listening. Paragraph skip is
just mpv's playlist-next. Everything lives in `~/.local/share/ear/`.

## the desk (`ear`)

`ear` opens the desk, the window in front of the pipeline (`ear-cli desk`
opens it too). If the voices are not installed yet, it offers to download them.

**One box for everything.** Paste or type text, paste a link, press Open a file,
or drop files on the window. The desk says what it found (text, a link, or a
file), and then there are two choices:

- **Listen now** speaks it right away. Whatever was playing stops; if it was a
  longer piece, its place is kept under Continue.
- **Save to shelf** makes the audio in the background for later. You can keep
  listening meanwhile.

While something is playing, New opens the same box over the text, and the audio
keeps going.

**The reader** lights up the paragraph being spoken and follows along. Click any
paragraph to jump there. Scroll away and a button offers the way back.

**The shelf panel** on the left has up to three groups:

- **Getting ready**: audio being made for the shelf.
- **Continue**: everything you stopped part way. Click a row to carry on from
  where you were. The x on a row removes it. The row's menu (the three dots, or
  a right click) has Play, Save to shelf, Rename and Remove. **Clear** empties
  the group, apart from what is loaded. Places untouched for `continue_days`
  (7 by default, 0 for never) leave Continue on their own.
- **Shelf**: finished audio, ready to play. The row's menu has Play, Rename and
  Remove.

A shelf item you stopped part way is listed under Continue as well. The x there
only takes it out of Continue; it stays on the shelf. Its menu there is shorter,
with no Save to shelf, and the last line reads **Remove from shelf**, which
removes the item itself. Removing or clearing
anything shows an Undo for 8 seconds.

**The player** at the bottom has the paragraph count, a progress bar to click or
drag, roughly how long is left, back and forward by paragraph, play, speed and
volume. **Aa** sets the text size, the line width, the look (**Night** or
**Paper**) and how much moves on screen.

Closing the desk stops playback and keeps your place. Audio being made for the
shelf carries on without it.

### Keys

| Key | What it does |
|---|---|
| Space | Play or pause |
| Left, Right | Back or forward one paragraph |
| `[` and `]` | Slower, faster |
| Page Up, Page Down, Home, End | Scroll the text |
| Escape | Close what is open, or go back to the current paragraph |
| Ctrl N | New |
| Ctrl V | Paste into a new box (outside a text field) |
| Ctrl O | Open a file |
| Ctrl B | Show or hide the shelf |
| Enter | Listen now, when the box holds one line |
| Ctrl Enter | Listen now |
| Shift Enter | New line in the box |
| Ctrl Shift Enter | Save to shelf |
| Ctrl plus, minus, zero | Make the whole desk bigger, smaller, or normal size |

Space, the arrows, the brackets and the scrolling keys act only while no text
field or button has the keyboard. The four Enter keys act inside the box, and
Escape acts anywhere.

### Size on screen

The desk follows the scale your system reports. If the system reports none, the
first run uses `EAR_SCALE` if it is set (for example `EAR_SCALE=1.5 ear`), then
`GDK_SCALE` or `QT_SCALE_FACTOR`, and otherwise picks 1.5 on a very wide
monitor. After that the desk remembers the size you set with Ctrl plus and
minus.

### Loudness

Speech is brought to a standard level, about -16 LUFS, when it is made, so it
sits beside other audio on your machine. `speech_gain_db` in the config makes it
louder or quieter, by up to 20 dB either way.

### Upgrading to 0.5.0

Audio made before 0.5.0 keeps its old, quieter level, so older shelf items are
quieter than new ones. An item that was half made before the upgrade gets about
7 dB louder where the newly made speech begins. To level an item, save its text
to the shelf again. Building from source now needs Rust 1.89 or newer.

## Config (optional)

`~/.config/ear/config.toml`:

```toml
threshold_chars = 1500
piper_voice = "en_GB-alan-medium"
kokoro_voice = "bm_lewis"
default_speed = 1.0
max_sessions = 20
continue_days = 7      # untouched items leave Continue after this many days; 0 is never
speech_gain_db = 0.0   # added to the standard speech level (-16 LUFS); above 0 is louder, 20 at most either way

# only for `ear-cli ship`
ship_remote = ""       # where rsync puts the feed, e.g. "myserver:/var/www/ear-shelf"
ship_url = ""          # the public address it is served from
ship_auth = ""         # "user:password", if the feed is behind basic auth
```

See `docs/aegix-integration.md` for dwm keybindings and a dwmblocks block.

MIT.

## Credits

Reader typeface: [Atkinson Hyperlegible](https://www.brailleinstitute.org/freefont/)
(Braille Institute, SIL Open Font License, see `ear-desk/assets/OFL.txt`),
embedded in the desk binary. TTS engines: [Piper](https://github.com/rhasspy/piper)
and [Kokoro](https://github.com/thewh1teagle/kokoro-onnx). Playback: mpv.

## Troubleshooting

**Build fails with "no default toolchain" (rustup users):** the AUR package
needs a working `cargo`. If you use rustup rather than the `rust` package,
run `rustup default stable` once, then rebuild.
