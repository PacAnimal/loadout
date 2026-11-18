//! Process signals the terminal layer cares about: termination (SIGTERM, SIGHUP, SIGINT) and
//! window resize (SIGWINCH). Handlers only set atomic flags.

use std::sync::atomic::{AtomicBool, Ordering};

static TERMINATE: AtomicBool = AtomicBool::new(false);
static RESIZED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_terminate(_: libc::c_int) {
    TERMINATE.store(true, Ordering::SeqCst);
}

extern "C" fn on_winch(_: libc::c_int) {
    RESIZED.store(true, Ordering::SeqCst);
}

fn install_one(sig: libc::c_int, handler: extern "C" fn(libc::c_int)) {
    // SAFETY: a zeroed sigaction is a valid starting value; sa_mask is initialised by sigemptyset.
    let mut sa: libc::sigaction = unsafe { std::mem::zeroed() };
    sa.sa_sigaction = handler as usize;
    sa.sa_flags = libc::SA_RESTART;
    // SAFETY: sa_mask points into the live struct above.
    unsafe { libc::sigemptyset(&mut sa.sa_mask) };
    // SAFETY: valid signal number and action; the handler only stores to an atomic (async-signal-safe).
    unsafe { libc::sigaction(sig, &sa, std::ptr::null_mut()) };
}

/// Installs the handlers. Safe to call more than once.
pub fn install() {
    for sig in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
        install_one(sig, on_terminate);
    }
    install_one(libc::SIGWINCH, on_winch);
}

/// A termination signal arrived.
pub fn terminate_requested() -> bool {
    TERMINATE.load(Ordering::SeqCst)
}

/// SIGWINCH arrived since the last call.
pub fn take_resized() -> bool {
    RESIZED.swap(false, Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handlers_set_flags() {
        install();
        on_winch(libc::SIGWINCH);
        assert!(take_resized());
        assert!(!take_resized());
    }
}
