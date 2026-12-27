//! One shell on a pseudo-terminal.

use std::ffi::CString;
use std::io;

pub struct Pty {
    pub fd: i32,
    pub pidfd: i32,
    pid: i32,
    queue: Vec<u8>, // input the child has not accepted yet
}

impl Pty {
    pub fn spawn(cols: usize, rows: usize, cwd: Option<&str>, cmd: &[String]) -> io::Result<Pty> {
        // Everything that allocates happens before the fork.
        let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or("/bin/sh".into());
        let args: Vec<CString> = match cmd {
            [] => vec![CString::new(shell)?],
            cmd => cmd.iter().map(|s| CString::new(s.as_str())).collect::<Result<_, _>>()?,
        };
        let mut argv: Vec<_> = args.iter().map(|a| a.as_ptr()).collect();
        argv.push(std::ptr::null());
        let cwd = cwd.and_then(|d| CString::new(d).ok());
        let size = winsize(cols, rows);
        let mut fd = -1;
        // SAFETY: single-threaded process, so the child may use libc freely until exec.
        unsafe {
            let pid = libc::forkpty(&mut fd, std::ptr::null_mut(), std::ptr::null(), &size);
            if pid < 0 {
                return Err(io::Error::last_os_error());
            }
            if pid == 0 {
                // Undo the ignored signals Rust and we set up; exec would keep them.
                for sig in [libc::SIGPIPE, libc::SIGCHLD] {
                    libc::signal(sig, libc::SIG_DFL);
                }
                if let Some(d) = cwd {
                    libc::chdir(d.as_ptr());
                }
                libc::setenv(c"TERM".as_ptr(), c"xterm-256color".as_ptr(), 1);
                libc::setenv(c"COLORTERM".as_ptr(), c"truecolor".as_ptr(), 1);
                for v in [c"COLUMNS", c"LINES", c"WINDOWID", c"VTE_VERSION", c"MUTERM_T0"] {
                    libc::unsetenv(v.as_ptr());
                }
                libc::execvp(argv[0], argv.as_ptr());
                libc::perror(argv[0]);
                libc::_exit(127);
            }
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK);
            let pidfd = libc::syscall(libc::SYS_pidfd_open, pid, 0) as i32;
            Ok(Pty { fd, pidfd, pid, queue: Vec::new() })
        }
    }

    pub fn resize(&self, cols: usize, rows: usize) {
        unsafe { libc::ioctl(self.fd, libc::TIOCSWINSZ, &winsize(cols, rows)) };
    }

    /// Bytes read, None if nothing is waiting, Some(0) once the child is gone.
    pub fn read(&self, buf: &mut [u8]) -> Option<usize> {
        let n = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n >= 0 {
            return Some(n as usize);
        }
        match io::Error::last_os_error().raw_os_error() {
            Some(libc::EAGAIN | libc::EINTR) => None,
            _ => Some(0),
        }
    }

    pub fn write(&mut self, data: &[u8]) {
        self.queue.extend_from_slice(data);
        self.flush();
    }

    pub fn flush(&mut self) {
        let mut done = 0;
        while done < self.queue.len() {
            let rest = &self.queue[done..];
            let n = unsafe { libc::write(self.fd, rest.as_ptr().cast(), rest.len()) };
            if n <= 0 {
                break;
            }
            done += n as usize;
        }
        self.queue.drain(..done);
        if self.queue.is_empty() && self.queue.capacity() > 4096 {
            self.queue = Vec::new();
        }
    }

    pub fn blocked(&self) -> bool {
        !self.queue.is_empty()
    }

    pub fn cwd(&self) -> Option<String> {
        let p = std::fs::read_link(format!("/proc/{}/cwd", self.pid)).ok()?;
        p.into_os_string().into_string().ok()
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        // Closing the master hangs up the shell.
        unsafe {
            libc::close(self.fd);
            libc::close(self.pidfd);
        }
    }
}

fn winsize(cols: usize, rows: usize) -> libc::winsize {
    libc::winsize { ws_col: cols as u16, ws_row: rows as u16, ws_xpixel: 0, ws_ypixel: 0 }
}
