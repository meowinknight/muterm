# μterm

A small, fast X11 terminal with tabs. XRender text, no toolkit, no OpenGL, no fontconfig.

    ./install.sh          # build, install to ~/.local/bin, add to the applications menu
    muterm --bench 100      # measure startup

| Keys | |
|---|---|
| Ctrl+Shift+T / W | new / close tab |
| Ctrl+Tab, Ctrl+PgUp/PgDn, Alt+1-9 | switch tab |
| Ctrl+Shift+C / V | copy / paste |
| Middle click, Shift+Insert | paste selection |
| Shift+PgUp/PgDn, wheel | scroll |
| Ctrl +/-/0 | zoom |
| Shift+mouse | select inside mouse-aware programs |

Options: `-d DIR`, `-e COMMAND ARGS...`

## Default terminal in XFCE

`install.sh` registers it; to select it, put this in `~/.config/xfce4/helpers.rc`:

    TerminalEmulator=muterm

## Config

`~/.config/muterm/muterm.conf`, all optional:

    font = /usr/share/fonts/dejavu/DejaVuSansMono.ttf
    size = 15
    scrollback = 5000
    cols = 100
    rows = 30
    pad = 4
    fg = d8dad8
    bg = 141517
    cursor = d8dad8
    color0 = 1d1f21

`color0` to `color255` set the palette. Bold and italic files are found next to `font`.

## Not supported

Wayland, compose/dead keys and input methods, combining marks, color emoji, ligatures,
rewrapping lines on resize.

The build targets this machine's CPU and static glibc; see `.cargo/config.toml`.
