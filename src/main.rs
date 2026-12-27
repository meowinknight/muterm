//! μterm: a small, fast terminal for X11.

mod config;
mod draw;
mod font;
mod keys;
mod pty;
mod term;

use config::Config;
use draw::Draw;
use pty::Pty;
use std::error::Error;
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};
use term::{Mouse, Point, Term};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::properties::WmSizeHints;
use x11rb::protocol::{Event, render, xproto::*};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use xkeysym::Keysym;

type Res<T> = Result<T, Box<dyn Error>>;

const FRAME: Duration = Duration::from_millis(7);
const SYNC_LIMIT: Duration = Duration::from_millis(150);
const USAGE: &str = "usage: muterm [-d DIR] [-e COMMAND [ARGS...]]
       muterm --bench [N]    measure startup over N launches";

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        WM_PROTOCOLS, WM_DELETE_WINDOW, _NET_WM_NAME, _NET_WM_ICON, UTF8_STRING, CLIPBOARD, TARGETS, INCR,
        MUTERM_PASTE, TEXT_PLAIN: b"text/plain;charset=utf-8",
    }
}

struct Tab {
    term: Term,
    parser: vte::Parser,
    pty: Pty,
    sync_since: Option<Instant>,
}

struct App {
    conn: RustConnection,
    atoms: Atoms,
    cfg: Config,
    draw: Draw,
    win: u32,
    tabs: Vec<Tab>,
    active: usize,
    size: (i32, i32), // latest window size, applied once events are drained
    full: bool,
    focused: bool,
    shown: bool,
    keymap: Option<keys::Keymap>,
    primary: String,
    clipboard: String,
    incoming: Option<Vec<u8>>, // INCR transfer in progress
    click: (u32, u32, Point),  // time, count, where
    anchor: Option<(Point, Point)>,
    held: Option<u8>, // button reported to a mouse-aware application
    mouse_cell: (usize, usize),
    bench: Option<u64>,
    bench_first: Option<u64>,
}

fn now_ns() -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut dir, mut cmd) = (None, Vec::new());
    while let Some(a) = args.next() {
        match a.as_str() {
            "-e" => cmd = args.by_ref().collect(),
            "-d" => dir = args.next(),
            "--bench" => return bench(args.next().and_then(|n| n.parse().ok()).unwrap_or(50)),
            _ => {
                println!("{USAGE}");
                std::process::exit((a != "-h" && a != "--help") as i32);
            }
        }
    }
    if let Err(e) = run(dir, cmd) {
        eprintln!("muterm: {e}");
        std::process::exit(1);
    }
}

/// Launch ourselves repeatedly; each child reports times since just before its exec.
fn bench(n: usize) {
    let exe = std::env::current_exe().expect("own path");
    let mut times = [Vec::new(), Vec::new()];
    for _ in 0..n.max(1) {
        let out = std::process::Command::new(&exe).env("MUTERM_T0", now_ns().to_string()).output().expect("launch");
        for (i, v) in String::from_utf8_lossy(&out.stdout).split_whitespace().enumerate().take(2) {
            times[i].push(v.parse::<f64>().unwrap_or(f64::NAN) / 1e6);
        }
    }
    for (name, t) in ["window on screen", "shell prompt drawn"].iter().zip(&mut times) {
        t.sort_by(f64::total_cmp);
        if let (Some(min), Some(max)) = (t.first(), t.last()) {
            println!("{name:<19} min {min:.2}  median {:.2}  max {max:.2} ms  ({} runs)", t[t.len() / 2], t.len());
        }
    }
}

fn run(dir: Option<String>, cmd: Vec<String>) -> Res<()> {
    unsafe { libc::signal(libc::SIGCHLD, libc::SIG_IGN) }; // children reap themselves
    let bench = std::env::var("MUTERM_T0").ok().and_then(|t| t.parse().ok());
    let cfg = Config::load();
    // Start the shell first: it loads while we talk to the X server.
    let tab = new_tab(&cfg, cfg.cols, cfg.rows, dir.as_deref(), &cmd)?;

    let (conn, screen) = RustConnection::connect(None).map_err(|e| format!("cannot reach the X server: {e}"))?;
    conn.prefetch_extension_information(render::X11_EXTENSION_NAME)?;
    let atoms = Atoms::new(&conn)?;
    let fonts = font::Fonts::new(&cfg.font, cfg.size).ok_or_else(|| format!("cannot load font {}", cfg.font))?;
    let w = fonts.cw * cfg.cols as i32 + 2 * cfg.pad;
    let h = fonts.ch * cfg.rows as i32 + 2 * cfg.pad;
    let (root, visual, depth) = {
        let s = &conn.setup().roots[screen];
        (s.root, s.root_visual, s.root_depth)
    };
    let win = conn.generate_id()?;
    let events = EventMask::EXPOSURE
        | EventMask::STRUCTURE_NOTIFY
        | EventMask::KEY_PRESS
        | EventMask::BUTTON_PRESS
        | EventMask::BUTTON_RELEASE
        | EventMask::POINTER_MOTION
        | EventMask::FOCUS_CHANGE
        | EventMask::PROPERTY_CHANGE;
    let aux = CreateWindowAux::new().event_mask(events).background_pixel(cfg.bg).bit_gravity(Gravity::NORTH_WEST);
    conn.create_window(depth, win, root, 0, 0, w as u16, h as u16, 0, WindowClass::INPUT_OUTPUT, visual, &aux)?;
    let atoms = atoms.reply()?;
    conn.change_property32(PropMode::REPLACE, win, atoms.WM_PROTOCOLS, AtomEnum::ATOM, &[atoms.WM_DELETE_WINDOW])?;
    conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, b"muterm\0Muterm\0")?;
    // 48x48 render of muterm.svg: width, height, then ARGB pixels as little-endian u32s.
    let icon = include_bytes!("icon.argb");
    let len = icon.len() as u32 / 4;
    conn.change_property(PropMode::REPLACE, win, atoms._NET_WM_ICON, AtomEnum::CARDINAL, 32, len, icon)?;
    let mut hints = WmSizeHints::new();
    hints.min_size = Some((fonts.cw * 4 + 2 * cfg.pad, fonts.ch * 2 + 2 * cfg.pad));
    hints.set_normal_hints(&conn, win)?;
    let draw = Draw::new(&conn, fonts, win, visual, depth, w, h)?;

    let mut app = App {
        conn,
        atoms,
        cfg,
        draw,
        win,
        tabs: vec![tab],
        active: 0,
        size: (w, h),
        full: true,
        focused: false,
        shown: false,
        keymap: None,
        primary: String::new(),
        clipboard: String::new(),
        incoming: None,
        click: (0, 0, (0, 0)),
        anchor: None,
        held: None,
        mouse_cell: (0, 0),
        bench,
        bench_first: None,
    };
    app.set_title()?;
    app.conn.map_window(win)?;
    app.main_loop()
}

fn new_tab(cfg: &Config, cols: usize, rows: usize, dir: Option<&str>, cmd: &[String]) -> Res<Tab> {
    let pty = Pty::spawn(cols, rows, dir, cmd)?;
    Ok(Tab { term: Term::new(cols, rows, cfg), parser: vte::Parser::new(), pty, sync_since: None })
}

impl App {
    fn main_loop(&mut self) -> Res<()> {
        let mut next_frame = Instant::now();
        let mut buf = [0u8; 8192];
        let mut fds: Vec<libc::pollfd> = Vec::new();
        loop {
            while let Some(e) = self.conn.poll_for_event()? {
                if !self.event(e)? {
                    return Ok(());
                }
            }
            self.apply_size()?;

            let now = Instant::now();
            let t = &mut self.tabs[self.active];
            if std::mem::take(&mut t.term.title_changed) {
                self.full |= self.tabs.len() > 1;
                self.set_title()?;
            }
            let t = &self.tabs[self.active];
            let mut wake = None;
            if self.shown && (self.full || t.term.dirty.contains(&true) || self.draw.cursor_moved(&t.term)) {
                let at = t.sync_since.map_or(next_frame, |s| next_frame.max(s + SYNC_LIMIT));
                if now >= at {
                    self.render()?;
                    next_frame = Instant::now() + FRAME;
                } else {
                    wake = Some(at - now);
                }
            }
            self.conn.flush()?;
            // Flushing can read events into the connection's own queue, where poll()
            // would not see them.
            if let Some(e) = self.conn.poll_for_event()? {
                if !self.event(e)? {
                    return Ok(());
                }
                continue;
            }

            fds.clear();
            let pfd = |fd, events| libc::pollfd { fd, events, revents: 0 };
            fds.push(pfd(self.conn.stream().as_raw_fd(), libc::POLLIN));
            for t in &self.tabs {
                fds.push(pfd(t.pty.fd, if t.pty.blocked() { libc::POLLIN | libc::POLLOUT } else { libc::POLLIN }));
                fds.push(pfd(t.pty.pidfd, libc::POLLIN));
            }
            let timeout = wake.map_or(-1, |d| d.as_micros().div_ceil(1000) as i32);
            unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout) };

            let mut closed = Vec::new();
            for (i, t) in self.tabs.iter_mut().enumerate() {
                let (io, exited) = (fds[1 + i * 2].revents, fds[2 + i * 2].revents != 0);
                if io & libc::POLLOUT != 0 {
                    t.pty.flush();
                }
                let mut gone = exited;
                if io & !libc::POLLOUT != 0 || exited {
                    // Read what is there, but give the window a turn under heavy output.
                    let until = Instant::now() + FRAME / 2;
                    while let Some(n) = t.pty.read(&mut buf) {
                        if n == 0 {
                            gone = true;
                            break;
                        }
                        t.parser.advance(&mut t.term, &buf[..n]);
                        if Instant::now() > until {
                            break;
                        }
                    }
                    if !t.term.out.is_empty() {
                        t.pty.write(&std::mem::take(&mut t.term.out));
                    }
                    t.sync_since = if t.term.sync { t.sync_since.or_else(|| Some(Instant::now())) } else { None };
                }
                if gone {
                    closed.push(i);
                }
            }
            for i in closed.into_iter().rev() {
                if !self.close_tab(i)? {
                    return Ok(());
                }
            }
        }
    }

    fn render(&mut self) -> Res<()> {
        let bar_h = self.bar_h();
        let titles: Vec<String> = if self.full && bar_h > 0 {
            self.tabs.iter().map(|t| tab_title(t).to_string()).collect()
        } else {
            Vec::new()
        };
        let bar = (bar_h > 0).then_some((&titles[..], self.active));
        let full = std::mem::take(&mut self.full);
        let t = &mut self.tabs[self.active];
        self.draw.frame(&self.conn, &self.cfg, &mut t.term, bar, bar_h, self.focused, full)?;
        if let Some(t0) = self.bench {
            self.conn.sync()?; // wait until the server has really drawn it
            let ms = now_ns() - t0;
            let first = *self.bench_first.get_or_insert(ms);
            if self.tabs[0].term.cursor().is_some_and(|c| c != (0, 0)) {
                println!("{first} {ms}");
                std::process::exit(0);
            }
        }
        Ok(())
    }

    // ---- layout and tabs ----

    /// The bar only exists with two or more tabs.
    fn bar_h(&self) -> i32 {
        if self.tabs.len() > 1 { self.draw.fonts.ch + 8 } else { 0 }
    }

    fn grid_size(&self) -> (usize, usize) {
        let f = &self.draw.fonts;
        let cols = (self.size.0 - 2 * self.cfg.pad) / f.cw;
        let rows = (self.size.1 - 2 * self.cfg.pad - self.bar_h()) / f.ch;
        (cols.clamp(2, 4000) as usize, rows.clamp(1, 4000) as usize)
    }

    fn apply_size(&mut self) -> Res<()> {
        if self.size != (self.draw.w, self.draw.h) {
            self.draw.resize(&self.conn, self.size.0, self.size.1)?;
            self.full = true;
        }
        let (cols, rows) = self.grid_size();
        for t in &mut self.tabs {
            if (cols, rows) != (t.term.cols, t.term.rows) {
                t.term.resize(cols, rows);
                t.pty.resize(cols, rows);
                self.full = true;
            }
        }
        Ok(())
    }

    fn open_tab(&mut self) -> Res<()> {
        let cwd = self.tabs[self.active].pty.cwd();
        let (cols, rows) = self.grid_size();
        match new_tab(&self.cfg, cols, rows, cwd.as_deref(), &[]) {
            Ok(t) => {
                self.tabs.insert(self.active + 1, t);
                self.switch(self.active + 1)?;
            }
            Err(e) => eprintln!("muterm: cannot open a tab: {e}"),
        }
        Ok(())
    }

    /// False once the last tab is gone.
    fn close_tab(&mut self, i: usize) -> Res<bool> {
        self.tabs.remove(i);
        if self.tabs.is_empty() {
            return Ok(false);
        }
        let next = if i < self.active { self.active - 1 } else { self.active.min(self.tabs.len() - 1) };
        self.switch(next)?;
        Ok(true)
    }

    fn switch(&mut self, i: usize) -> Res<()> {
        self.active = i;
        self.full = true;
        self.anchor = None;
        self.held = None;
        self.set_title()
    }

    fn set_title(&self) -> Res<()> {
        let title = tab_title(&self.tabs[self.active]);
        let a = &self.atoms;
        self.conn.change_property8(PropMode::REPLACE, self.win, a._NET_WM_NAME, a.UTF8_STRING, title.as_bytes())?;
        self.conn.change_property8(PropMode::REPLACE, self.win, AtomEnum::WM_NAME, a.UTF8_STRING, title.as_bytes())?;
        Ok(())
    }

    fn zoom(&mut self, size: f32) -> Res<()> {
        self.draw.set_font_size(&self.conn, size.clamp(6.0, 72.0))?;
        self.full = true;
        Ok(())
    }

    fn send(&mut self, data: &[u8]) {
        self.tabs[self.active].pty.write(data);
    }

    // ---- events ----

    fn event(&mut self, e: Event) -> Res<bool> {
        match e {
            Event::Expose(e) => {
                if !self.shown {
                    self.shown = true;
                } else if !self.full && self.size == (self.draw.w, self.draw.h) {
                    self.draw.present(&self.conn, e.y as i32, e.height as i32)?;
                }
            }
            Event::ConfigureNotify(e) => self.size = ((e.width as i32).max(1), (e.height as i32).max(1)),
            Event::KeyPress(e) => self.key(e)?,
            Event::ButtonPress(e) => return self.press(e),
            Event::ButtonRelease(e) => self.release(e)?,
            Event::MotionNotify(e) => self.motion(e),
            Event::FocusIn(e) => self.focus(true, e.mode),
            Event::FocusOut(e) => self.focus(false, e.mode),
            Event::MappingNotify(_) => self.keymap = None,
            Event::ClientMessage(e) if e.data.as_data32()[0] == self.atoms.WM_DELETE_WINDOW => return Ok(false),
            Event::SelectionRequest(e) => self.give_selection(e)?,
            Event::SelectionClear(e) if e.selection == AtomEnum::PRIMARY.into() => {
                self.primary = String::new();
                self.tabs.iter_mut().for_each(|t| t.term.select(None));
            }
            Event::SelectionClear(_) => self.clipboard = String::new(),
            Event::SelectionNotify(e) if e.property != x11rb::NONE => self.receive()?,
            Event::PropertyNotify(e)
                if e.atom == self.atoms.MUTERM_PASTE
                    && e.state == Property::NEW_VALUE
                    && self.incoming.is_some() =>
            {
                self.receive()?
            }
            Event::Error(e) => eprintln!("muterm: X error: {e:?}"),
            _ => {}
        }
        Ok(true)
    }

    fn focus(&mut self, on: bool, mode: NotifyMode) {
        if mode == NotifyMode::GRAB || mode == NotifyMode::UNGRAB || on == self.focused {
            return;
        }
        self.focused = on;
        let t = &mut self.tabs[self.active];
        t.term.damage_all();
        if t.term.focus_events {
            t.pty.write(if on { b"\x1b[I" } else { b"\x1b[O" });
        }
    }

    fn key(&mut self, e: KeyPressEvent) -> Res<()> {
        if self.keymap.is_none() {
            let (min, max) = (self.conn.setup().min_keycode, self.conn.setup().max_keycode);
            let r = self.conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
            self.keymap = Some(keys::Keymap { min, per: r.keysyms_per_keycode as usize, syms: r.keysyms });
        }
        let state = u16::from(e.state);
        let sym = self.keymap.as_ref().map_or(Keysym::new(0), |k| k.lookup(e.detail, state));
        let (shift, ctrl, alt) = (state & keys::SHIFT != 0, state & keys::CTRL != 0, state & keys::ALT != 0);
        let n = self.tabs.len();
        let page = self.tabs[self.active].term.rows as isize;
        match sym {
            Keysym::T | Keysym::t if ctrl && shift => return self.open_tab(),
            Keysym::W | Keysym::w if ctrl && shift => {
                // Hang up; the tab closes when the shell exits, or now if there are others.
                if n > 1 {
                    self.close_tab(self.active)?;
                } else {
                    self.tabs.clear();
                    std::process::exit(0);
                }
                return Ok(());
            }
            Keysym::C | Keysym::c if ctrl && shift => {
                let s = self.tabs[self.active].term.selected_text();
                if !s.is_empty() {
                    self.clipboard = s;
                    self.conn.set_selection_owner(self.win, self.atoms.CLIPBOARD, e.time)?;
                }
                return Ok(());
            }
            Keysym::V | Keysym::v if ctrl && shift => return self.ask_paste(self.atoms.CLIPBOARD, e.time),
            Keysym::Insert if shift => return self.ask_paste(AtomEnum::PRIMARY.into(), e.time),
            Keysym::Tab | Keysym::ISO_Left_Tab if ctrl => {
                return self.switch((self.active + if shift { n - 1 } else { 1 }) % n);
            }
            Keysym::Next if ctrl => return self.switch((self.active + 1) % n),
            Keysym::Prior if ctrl => return self.switch((self.active + n - 1) % n),
            Keysym::Prior if shift => {
                self.tabs[self.active].term.scroll_view(page / 2);
                return Ok(());
            }
            Keysym::Next if shift => {
                self.tabs[self.active].term.scroll_view(-page / 2);
                return Ok(());
            }
            Keysym::plus | Keysym::equal | Keysym::KP_Add if ctrl => return self.zoom(self.draw.fonts.size() + 1.0),
            Keysym::minus | Keysym::KP_Subtract if ctrl => return self.zoom(self.draw.fonts.size() - 1.0),
            Keysym::_0 | Keysym::KP_0 if ctrl => return self.zoom(self.cfg.size),
            _ => {}
        }
        if let (true, Some(d @ '1'..='9')) = (alt && n > 1, sym.key_char()) {
            let i = d as usize - '1' as usize;
            return if i < n { self.switch(i) } else { Ok(()) };
        }
        let bytes = keys::encode(sym, state, self.tabs[self.active].term.app_cursor);
        if !bytes.is_empty() {
            self.tabs[self.active].term.scroll_view(isize::MIN / 2);
            self.send(&bytes);
        }
        Ok(())
    }

    // ---- mouse ----

    fn cell_at(&self, x: i16, y: i16) -> (usize, usize) {
        let (f, t) = (&self.draw.fonts, &self.tabs[self.active].term);
        let cx = (x as i32 - self.cfg.pad).max(0) / f.cw;
        let cy = (y as i32 - self.cfg.pad - self.bar_h()).max(0) / f.ch;
        ((cx as usize).min(t.cols - 1), (cy as usize).min(t.rows - 1))
    }

    /// Send a mouse report if the application asked for them. Shift bypasses that.
    fn report(&mut self, button: u8, up: bool, state: u16, (x, y): (usize, usize)) -> bool {
        let t = &mut self.tabs[self.active];
        if t.term.mouse == Mouse::Off || state & keys::SHIFT != 0 {
            return false;
        }
        let mods = if state & keys::ALT != 0 { 8 } else { 0 } + if state & keys::CTRL != 0 { 16 } else { 0 };
        if t.term.mouse_sgr {
            let end = if up { 'm' } else { 'M' };
            t.pty.write(format!("\x1b[<{};{};{}{end}", button + mods, x + 1, y + 1).as_bytes());
        } else {
            let b = if up { 3 } else { button };
            let pos = |v: usize| (v + 33).min(255) as u8;
            t.pty.write(&[0x1b, b'[', b'M', 32 + b + mods, pos(x), pos(y)]);
        }
        true
    }

    fn press(&mut self, e: ButtonPressEvent) -> Res<bool> {
        let bar_h = self.bar_h();
        if (e.event_y as i32) < bar_h {
            let n = self.tabs.len();
            let i = (e.event_x.max(0) as i32 / self.draw.tab_width(n)) as usize;
            match e.detail {
                1 if i < n => self.switch(i)?,
                2 if i < n => return self.close_tab(i),
                4 => self.switch((self.active + n - 1) % n)?,
                5 => self.switch((self.active + 1) % n)?,
                _ => {}
            }
            return Ok(true);
        }
        let cell = self.cell_at(e.event_x, e.event_y);
        let button = match e.detail {
            1..=3 => e.detail - 1,
            4..=7 => 60 + e.detail,
            _ => return Ok(true),
        };
        if self.report(button, false, u16::from(e.state), cell) {
            self.held = (button < 3).then_some(button);
            self.mouse_cell = cell;
            return Ok(true);
        }
        let term = &mut self.tabs[self.active].term;
        match e.detail {
            1 => {
                let p = (term.view_top() + cell.1, cell.0);
                let again = e.time.wrapping_sub(self.click.0) < 350 && self.click.2 == p;
                self.click = (e.time, if again { self.click.1 % 3 + 1 } else { 1 }, p);
                let sel = match self.click.1 {
                    1 => (p, p),
                    2 => term.word_at(p),
                    _ => ((p.0, 0), (p.0, term.cols - 1)),
                };
                term.select((self.click.1 > 1).then_some(sel));
                self.anchor = Some(sel);
            }
            2 => self.ask_paste(AtomEnum::PRIMARY.into(), e.time)?,
            4 | 5 if term.alt => {
                // Full-screen programs without mouse support get arrow keys.
                let key: &[u8] = match (e.detail, term.app_cursor) {
                    (4, true) => b"\x1bOA",
                    (4, false) => b"\x1b[A",
                    (_, true) => b"\x1bOB",
                    (_, false) => b"\x1b[B",
                };
                self.send(&key.repeat(3));
            }
            4 => term.scroll_view(3),
            5 => term.scroll_view(-3),
            _ => {}
        }
        Ok(true)
    }

    fn release(&mut self, e: ButtonReleaseEvent) -> Res<()> {
        if let Some(b) = self.held.filter(|b| b + 1 == e.detail) {
            self.held = None;
            let cell = self.cell_at(e.event_x, e.event_y);
            self.report(b, true, u16::from(e.state) & !keys::SHIFT, cell);
        } else if e.detail == 1 && self.anchor.take().is_some() {
            let s = self.tabs[self.active].term.selected_text();
            if !s.is_empty() {
                self.primary = s;
                self.conn.set_selection_owner(self.win, AtomEnum::PRIMARY.into(), e.time)?;
            }
        }
        Ok(())
    }

    fn motion(&mut self, e: MotionNotifyEvent) {
        let cell = self.cell_at(e.event_x, e.event_y);
        let mode = self.tabs[self.active].term.mouse;
        if let Some((a, b)) = self.anchor {
            // Dragging past an edge scrolls.
            let top = self.bar_h() + self.cfg.pad;
            let term = &mut self.tabs[self.active].term;
            if (e.event_y as i32) < top {
                term.scroll_view(1);
            } else if e.event_y as i32 >= top + term.rows as i32 * self.draw.fonts.ch {
                term.scroll_view(-1);
            }
            let p = (term.view_top() + cell.1, cell.0);
            if term.selection.is_none() && p == a {
                return;
            }
            let (from, to) = match self.click.1 {
                2 => term.word_at(p),
                3 => ((p.0, 0), (p.0, term.cols - 1)),
                _ => (p, p),
            };
            term.select(Some(if p < a { (from, b) } else { (a, to.max(b)) }));
        } else if cell != self.mouse_cell {
            self.mouse_cell = cell;
            match (mode, self.held) {
                (Mouse::Drag | Mouse::Motion, Some(b)) => {
                    self.report(b + 32, false, u16::from(e.state), cell);
                }
                (Mouse::Motion, None) => {
                    self.report(35, false, u16::from(e.state), cell);
                }
                _ => {}
            }
        }
    }

    // ---- clipboard ----

    fn ask_paste(&mut self, selection: Atom, time: u32) -> Res<()> {
        let a = &self.atoms;
        self.incoming = None;
        self.conn.convert_selection(self.win, selection, a.UTF8_STRING, a.MUTERM_PASTE, time)?;
        Ok(())
    }

    fn receive(&mut self) -> Res<()> {
        let r = self.conn.get_property(true, self.win, self.atoms.MUTERM_PASTE, AtomEnum::ANY, 0, u32::MAX / 4)?.reply()?;
        if r.type_ == self.atoms.INCR {
            self.incoming = Some(Vec::new());
            return Ok(());
        }
        match &mut self.incoming {
            // Large pastes arrive in pieces, ended by an empty one.
            Some(v) if !r.value.is_empty() => v.extend(r.value),
            Some(v) => {
                let v = std::mem::take(v);
                self.incoming = None;
                self.paste(&v);
            }
            None => self.paste(&r.value),
        }
        Ok(())
    }

    fn paste(&mut self, data: &[u8]) {
        // Drop control characters so pasted text cannot end the bracket or send keys.
        let text: String = String::from_utf8_lossy(data)
            .replace("\r\n", "\r")
            .chars()
            .map(|c| if c == '\n' { '\r' } else { c })
            .filter(|&c| c == '\r' || c == '\t' || !c.is_control())
            .collect();
        let t = &mut self.tabs[self.active];
        t.term.scroll_view(isize::MIN / 2);
        t.pty.write(&if t.term.bracketed { format!("\x1b[200~{text}\x1b[201~") } else { text }.into_bytes());
    }

    fn give_selection(&mut self, e: SelectionRequestEvent) -> Res<()> {
        let a = &self.atoms;
        let text = if e.selection == a.CLIPBOARD { &self.clipboard } else { &self.primary };
        let mut property = if e.property == x11rb::NONE { e.target } else { e.property };
        if e.target == a.TARGETS {
            let list = [a.TARGETS, a.UTF8_STRING, a.TEXT_PLAIN, AtomEnum::STRING.into()];
            self.conn.change_property32(PropMode::REPLACE, e.requestor, property, AtomEnum::ATOM, &list)?;
        } else if [a.UTF8_STRING, a.TEXT_PLAIN, AtomEnum::STRING.into()].contains(&e.target)
            && text.len() + 64 < self.conn.maximum_request_bytes()
        {
            self.conn.change_property8(PropMode::REPLACE, e.requestor, property, e.target, text.as_bytes())?;
        } else {
            property = x11rb::NONE;
        }
        let reply = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: e.time,
            requestor: e.requestor,
            selection: e.selection,
            target: e.target,
            property,
        };
        self.conn.send_event(false, e.requestor, EventMask::NO_EVENT, reply)?;
        Ok(())
    }
}

fn tab_title(t: &Tab) -> &str {
    if t.term.title.is_empty() { "μterm" } else { &t.term.title }
}
