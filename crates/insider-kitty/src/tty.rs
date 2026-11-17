//! Controlling terminal access: `/dev/tty`, poll-with-timeout reads and `TIOCGWINSZ`.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::time::{Duration, Instant};

/// The controlling terminal opened read/write.
#[derive(Debug)]
pub struct Tty {
    file: File,
}

/// Terminal size from `TIOCGWINSZ`; pixel fields are 0 when the terminal does not report them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WinSize {
    pub cols: u16,
    pub rows: u16,
    pub px_width: u16,
    pub px_height: u16,
}

impl WinSize {
    /// Cell size in pixels, if the terminal reports pixel dimensions.
    pub fn cell_px(&self) -> Option<(u16, u16)> {
        if self.cols == 0 || self.rows == 0 {
            return None;
        }
        let (w, h) = (self.px_width / self.cols, self.px_height / self.rows);
        (w > 0 && h > 0).then_some((w, h))
    }
}

impl Tty {
    pub fn open() -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open("/dev/tty")?;
        Ok(Self { file })
    }

    /// Wraps an already open terminal file (e.g. a pty).
    pub fn from_file(file: File) -> Self {
        Self { file }
    }

    pub fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    pub fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.file.write_all(bytes)?;
        self.file.flush()
    }

    /// Waits up to `timeout` for input, then reads what is available. `Ok(0)` means timeout;
    /// a hang-up is `UnexpectedEof`.
    pub fn read_timeout(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        read_timeout_fd(self.fd(), buf, timeout)
    }

    pub fn winsize(&self) -> io::Result<WinSize> {
        winsize(self.fd())
    }
}

/// Waits until `fd` is readable or `timeout` elapses; retries on `EINTR`. Sleeps in the kernel, never spins.
/// A hang-up counts as readable so the following read reports end of file.
pub fn poll_readable(fd: RawFd, timeout: Duration) -> io::Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match wait_readable(fd, left) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

// macos poll(2) does not support tty devices (POLLNVAL), so use select there
#[cfg(target_vendor = "apple")]
fn wait_readable(fd: RawFd, timeout: Duration) -> io::Result<bool> {
    if fd < 0 || fd as usize >= libc::FD_SETSIZE {
        return Err(io::Error::from_raw_os_error(libc::EBADF));
    }
    let mut tv = libc::timeval {
        tv_sec: timeout.as_secs().min(i32::MAX as u64) as libc::time_t,
        tv_usec: timeout.subsec_micros() as libc::suseconds_t,
    };
    // SAFETY: fd_set is plain data; zeroed is a valid empty set before FD_ZERO.
    let mut read: libc::fd_set = unsafe { std::mem::zeroed() };
    // SAFETY: read is a valid fd_set and 0 <= fd < FD_SETSIZE.
    unsafe {
        libc::FD_ZERO(&mut read);
        libc::FD_SET(fd, &mut read);
    }
    // SAFETY: pointers are valid for the call; unused sets are null.
    let r = unsafe { libc::select(fd + 1, &mut read, std::ptr::null_mut(), std::ptr::null_mut(), &mut tv) };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: read is a valid fd_set and fd is in range.
    Ok(r > 0 && unsafe { libc::FD_ISSET(fd, &read) })
}

#[cfg(not(target_vendor = "apple"))]
fn wait_readable(fd: RawFd, timeout: Duration) -> io::Result<bool> {
    let ms = timeout.as_millis().min(i32::MAX as u128) as libc::c_int;
    // round sub-millisecond waits up so they still sleep
    let ms = if ms == 0 && !timeout.is_zero() { 1 } else { ms };
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: pfd is a valid pollfd and nfds is 1.
    let r = unsafe { libc::poll(&mut pfd, 1, ms) };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    if r == 0 {
        return Ok(false);
    }
    if pfd.revents & libc::POLLNVAL != 0 {
        return Err(io::Error::from_raw_os_error(libc::EBADF));
    }
    if pfd.revents & libc::POLLIN == 0 && pfd.revents & libc::POLLERR != 0 {
        return Err(io::Error::from_raw_os_error(libc::EIO));
    }
    Ok(pfd.revents & (libc::POLLIN | libc::POLLHUP) != 0)
}

/// Reads after a successful wait: `Ok(0)` from a readable fd is end of file.
pub fn read_ready(fd: RawFd, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        // SAFETY: buf is valid for buf.len() writable bytes.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            return Ok(n as usize);
        }
        if n == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        let e = io::Error::last_os_error();
        match e.kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::WouldBlock => return Ok(0),
            _ => return Err(e),
        }
    }
}

/// Waits up to `timeout` for input on `fd`, then reads it. `Ok(0)` means timeout; end of file is `UnexpectedEof`.
pub fn read_timeout_fd(fd: RawFd, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
    if buf.is_empty() || !poll_readable(fd, timeout)? {
        return Ok(0);
    }
    read_ready(fd, buf)
}

/// Reads the window size of the terminal behind `fd`.
pub fn winsize(fd: RawFd) -> io::Result<WinSize> {
    let mut ws = libc::winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: TIOCGWINSZ writes one winsize into the valid pointer.
    let r = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(WinSize {
        cols: ws.ws_col,
        rows: ws.ws_row,
        px_width: ws.ws_xpixel,
        px_height: ws.ws_ypixel,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_px_from_winsize() {
        let ws = WinSize {
            cols: 100,
            rows: 50,
            px_width: 1000,
            px_height: 1100,
        };
        assert_eq!(ws.cell_px(), Some((10, 22)));
        assert_eq!(WinSize::default().cell_px(), None);
        let tiny = WinSize {
            cols: 100,
            rows: 50,
            px_width: 50,
            px_height: 1100,
        };
        assert_eq!(tiny.cell_px(), None);
    }

    #[test]
    fn pty_read_timeout_data_and_hangup() {
        let (master, slave) = pty::open_pair().unwrap();
        let mut tty = Tty::from_file(slave);
        let mut buf = [0u8; 64];
        // silent peer: the timeout result, never data
        assert_eq!(tty.read_timeout(&mut buf, Duration::from_millis(20)).unwrap(), 0);
        let mut m = master.try_clone().unwrap();
        m.write_all(b"hi").unwrap();
        // the timeout only bounds a hang
        assert_eq!(tty.read_timeout(&mut buf, Duration::from_secs(2)).unwrap(), 2);
        assert_eq!(&buf[..2], b"hi");
        drop(m);
        drop(master);
        let r = tty.read_timeout(&mut buf, Duration::from_secs(2));
        assert!(r.is_err(), "{r:?}");
    }
}

/// Test-only pseudo terminal pairs.
#[cfg(test)]
pub(crate) mod pty {
    use std::fs::File;
    use std::io;
    use std::os::fd::FromRawFd;

    /// Opens a raw-mode pty; returns `(master, slave)`.
    pub fn open_pair() -> io::Result<(File, File)> {
        let (mut master, mut slave) = (-1, -1);
        let mut ws = libc::winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 800,
            ws_ypixel: 480,
        };
        // SAFETY: valid out-pointers; name and termios are optional (null).
        let r = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                // `*const` on linux, `*mut` on macos
                &raw mut ws,
            )
        };
        if r < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openpty returned two fresh fds owned by the files below.
        let (master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
        // SAFETY: termios is plain data filled by tcgetattr before use.
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: slave is an open tty fd and t is a valid termios.
        unsafe {
            use std::os::fd::AsRawFd;
            if libc::tcgetattr(slave.as_raw_fd(), &mut t) == 0 {
                libc::cfmakeraw(&mut t);
                libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &t);
            }
        }
        Ok((master, slave))
    }
}
