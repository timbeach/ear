# Aegix integration

## dwm (config.h)

```c
/* ear: speak selection / toggle playback */
static const char *ear_sel[]    = { "ear-cli", "sel", NULL };
static const char *ear_toggle[] = { "ear-cli", "toggle", NULL };
```

In the keys array:

```c
{ MODKEY,             XK_e,  spawn,  {.v = ear_sel } },
{ MODKEY|ShiftMask,   XK_e,  spawn,  {.v = ear_toggle } },
```

Then: `cd ~/.local/src/dwm && sudo make clean install`, restart with
Mod+Shift+Q.

Workflow: highlight text anywhere (browser, st, PDF viewer) → MOD+e → it's
speaking. MOD+Shift+e pauses/resumes.

## ear (the desk GUI)

Launch from dmenu (`ear`); no .desktop file is needed on Aegix. If you
want it floating or on a fixed tag, add a dwm rule for class "ear".

## dwmblocks

Add a block running `ear-cli status --short` every ~5 seconds. It prints
`▶ 12/48 <title>` while playing (⏸ when paused), and nothing when idle, so
the bar stays clean.
