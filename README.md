<div align="center">

<img src="muterm.svg" width="96" alt="">

# μterm

**A terminal that is there before you've let go of the key.**

[Start](#start) ·
[Keys](#keys) ·
[Settings](#settings) ·
[Measured](#measured) ·
[Why it is fast](#why-it-is-fast) ·
[What it can't do](#what-it-cant-do)

![μterm with two tabs, showing its own startup benchmark, text styles, colors and line drawing](docs/screenshot.png)

*Two tabs, true color, and lines that join without gaps. The times at the top are its own, from `muterm --bench`.*

</div>

---

μterm is a small terminal for X11, written in Rust. It opens in about 6 ms, needs about 2.4 MB of memory, and does nothing at
all while you aren't using it. It has tabs, scrollback, true color and mouse support, and no toolkit, no OpenGL and no
settings window.

The μ is the one from *micro*. The command is `muterm`, because nobody has a μ on their keyboard.

## Start

μterm runs on Linux with X11. It needs [Rust](https://rustup.rs) to be built, a C linker such as `gcc`, and the static version
of glibc, which some distributions keep in a package of its own.

```sh
git clone https://github.com/meowinknight/muterm
cd muterm
./install.sh
```

This puts the command into `~/.local/bin` and μterm into the applications menu, without root. Run it again to update.

```sh
muterm                       # open a window
muterm -d ~/Projects         # start in a folder
muterm -e htop               # run a program instead of the shell
muterm --bench 100           # measure the startup, over 100 windows
```

The build is made for the processor it is built on. To copy it to other machines, take `target-cpu=native` out of
[`.cargo/config.toml`](.cargo/config.toml) first.

### As the default terminal in XFCE

`install.sh` tells XFCE about it. To choose it, put this line into `~/.config/xfce4/helpers.rc`:

```ini
TerminalEmulator=muterm
```

## Keys

| | |
|---|---|
| **Ctrl+Shift+T**, **Ctrl+Shift+W** | open a tab in the same folder, close it |
| **Ctrl+Tab**, **Ctrl+PgUp** / **PgDn**, **Alt+1** to **9** | change tabs |
| **Ctrl+Shift+C**, **Ctrl+Shift+V** | copy, paste |
| **Middle click**, **Shift+Insert** | paste what was last selected |
| **Double click**, **triple click** | select a word, a line |
| **Shift+PgUp** / **PgDn**, **wheel** | scroll back |
| **Ctrl +**, **Ctrl -**, **Ctrl 0** | bigger, smaller, normal text |
| **Shift** with the mouse | select inside programs that use the mouse themselves |

The tab bar is only there when there are two tabs or more. On it, click to change, middle click to close, and scroll to go
through them.

![nvim with syntax highlighting in the second tab](docs/nvim.png)

## Settings

All of them are optional, and go into `~/.config/muterm/muterm.conf`. These are the defaults:

```ini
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
```

| | |
|---|---|
| **`font`** | The file, not the name. Bold and italic are found next to it. Without this, the first one found of a few usual places |
| **`size`** | Pixels, not points |
| **`scrollback`** | Lines for each tab. Memory is only used for lines that exist |
| **`cols`**, **`rows`** | The size of a new window, in characters |
| **`pad`** | Pixels around the text |
| **`color0`** to **`color255`** | The palette. The first 16 are the ones programs use most |

A new window reads the file again. A line it doesn't understand is named on standard error, and skipped.

## Measured

A Ryzen 5 9600X with XFCE, against the terminal that comes with it:

| | μterm | xfce4-terminal 1.2.0 |
|---|--:|--:|
| **Start to window**, median of 40 | 6.3 ms | 45.4 ms |
| **Start to window**, slowest of 40 | 17.3 ms | 55.5 ms |
| **Memory**, new window | 2.4 MB | 38.7 MB |
| **Memory**, shared parts divided up | 2.2 MB | 13.3 MB |
| **`cat` of 100 MB of text**, median of 5 | 0.74 s | 1.09 s |

With all 5,000 lines of scrollback in use, μterm was at 7.4 MB.

### Read this before you quote it

"Start to window" is from starting the program until the window manager lists its window, taken the same way for both. That
says nothing about what is in the window. `muterm --bench` is stricter and waits until the X server has drawn the first
picture, prompt included: 6.4 ms in the middle over 200 windows. Single starts do go over 10 ms.

xfce4-terminal ran with `--disable-server`, so that each window is a new process. Normally its windows share one, and every
window after the first is cheaper than this table says. It also does more: it has menus, a settings window and proper text
shaping.

The memory is that of the process. The letters and the picture of the window are kept by the X server, and aren't counted.

## Why it is fast

Mostly because of what it doesn't load.

| | |
|---|---|
| **No toolkit, no OpenGL** | It speaks to the X server directly, over a socket |
| **No fontconfig** | The font is a file at a known place, so nothing has to be searched |
| **Linked statically** | There are no libraries to find and load at the start |
| **The shell starts first** | It gets ready while the window is being made |
| **Fonts are mapped, not read** | Only the parts with letters that were used get loaded, and each letter is drawn once |
| **Letters live in the X server** | A picture is sent as a list of letters, one request for each color, and never as pixels |
| **Only changed lines are drawn** | and at most about 140 times a second, however fast the text comes |
| **It sleeps** | No timers and no blinking cursor: without input there isn't a single wakeup |

A character takes 12 bytes, and lines in the scrollback are stored without the empty space at their end.

## What it can't do

- **X11 only.** There is no Wayland version.
- **No dead keys, compose key or input methods.** Accents only work if your layout has them on a key of their own.
- **No combining marks, color emoji or ligatures.**
- **Long lines aren't wrapped again** when the window gets narrower. They are cut off.
- **Few fallback fonts.** Characters your font lacks are looked for in DejaVu, Noto and Liberation, in the usual places. If they
  aren't there, you see a box.
- **It is young.** It was tried with bash and nvim, on one machine.

## Building on it

```sh
cargo build --release     # target/release/muterm
cargo test --release      # the terminal itself, without a window
```

About 2,600 lines of Rust, in seven files:

| | |
|---|---|
| [`main.rs`](src/main.rs) | The window, tabs, mouse, clipboard and the main loop |
| [`term.rs`](src/term.rs) | The screen, scrollback and escape sequences, with the tests. It knows nothing about X11 |
| [`draw.rs`](src/draw.rs) | Drawing with XRender |
| [`font.rs`](src/font.rs) | From font files to letters |
| [`keys.rs`](src/keys.rs) | From keys to what programs expect |
| [`pty.rs`](src/pty.rs) | Starting the shell and talking to it |
| [`config.rs`](src/config.rs) | The settings and their defaults |

One of the tests throws 300,000 random escape sequences at it, with resizes in between, and it has to survive.

It stands on [x11rb](https://crates.io/crates/x11rb), [vte](https://crates.io/crates/vte),
[ab_glyph](https://crates.io/crates/ab_glyph), [xkeysym](https://crates.io/crates/xkeysym),
[unicode-width](https://crates.io/crates/unicode-width) and [libc](https://crates.io/crates/libc).

## License

[GNU General Public License, version 3](LICENSE). You may use, change and share it. If you pass on a changed version, it has to
stay under the same license, with its source.

Copyright (C) 2026 meowinknight. It comes without any warranty.
