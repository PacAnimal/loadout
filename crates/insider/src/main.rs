// no console window when started from Explorer; a console parent is re-attached in `attach_console`
#![cfg_attr(windows, windows_subsystem = "windows")]

mod dump;

/// A GUI-subsystem process starts without standard handles. When started from a console with
/// nothing redirected, attach to that console so `--dump` and errors print there; redirected
/// handles (files, pipes) are valid already and are left alone.
#[cfg(windows)]
fn attach_console() {
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    };
    let valid = |which| {
        // SAFETY: GetStdHandle only reads the process's handle table; any value is fine.
        let h = unsafe { GetStdHandle(which) };
        !h.is_null() && h as isize != -1
    };
    if !valid(STD_OUTPUT_HANDLE) && !valid(STD_ERROR_HANDLE) {
        // SAFETY: no pointers; fails harmlessly when the parent has no console.
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
}

fn main() {
    #[cfg(windows)]
    attach_console();
    let args: Vec<String> = std::env::args().collect();
    if args.iter().skip(1).any(|a| a == "--dump") {
        let demo = args.iter().skip(1).any(|a| insider::demo::Demo::parse(a).is_some());
        if let Err(e) = dump::dump(demo) {
            eprintln!("insider: {e}");
            std::process::exit(1);
        }
        return;
    }
    if let Err(e) = insider::run(insider::Args::parse(args)) {
        eprintln!("insider: {e}");
        std::process::exit(1);
    }
}
