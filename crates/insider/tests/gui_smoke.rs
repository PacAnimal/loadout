//! Opens the real window (`insider --gui`) on macOS, waits for the frame dump to show the app, then
//! stops it with SIGTERM and expects a clean exit.
#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const DEADLINE: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(50);

/// Kills the child if the test fails before it exits.
struct Guard(Option<Child>);

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(c) = &mut self.0 {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn frame_number(dump: &str) -> Option<u64> {
    dump.lines()
        .find_map(|l| l.strip_prefix("frame: "))?
        .trim()
        .parse()
        .ok()
}

/// The dump once it shows `display: appkit`, two presented frames and the summary page.
fn ready(path: &Path) -> Option<String> {
    let dump = std::fs::read_to_string(path).ok()?;
    let ok = dump.lines().next() == Some("display: appkit")
        && frame_number(&dump).is_some_and(|n| n >= 2)
        && dump.contains("INSIDER")
        && dump.contains("SUMMARY");
    ok.then_some(dump)
}

#[test]
fn gui_opens_draws_and_exits_on_sigterm() {
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("gui-home-{}", std::process::id()));
    std::fs::create_dir_all(&home).expect("create temp home");
    let dump = home.join("dump.txt");
    let child = Command::new(env!("CARGO_BIN_EXE_insider"))
        .arg("--gui")
        .env("INSIDER_GUI_DUMP", &dump)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn insider --gui");
    let mut guard = Guard(Some(child));
    let pid = guard.0.as_ref().map(Child::id).unwrap_or_default();

    let start = Instant::now();
    let text = loop {
        if let Some(t) = ready(&dump) {
            break t;
        }
        if let Some(status) = guard.0.as_mut().and_then(|c| c.try_wait().ok().flatten()) {
            panic!("insider --gui exited early with {status}");
        }
        let last = std::fs::read_to_string(&dump).unwrap_or_default();
        assert!(
            start.elapsed() < DEADLINE,
            "no ready dump within {DEADLINE:?}; last:\n{last}"
        );
        std::thread::sleep(POLL);
    };
    let size = text.lines().nth(1).unwrap_or_default();
    assert!(size.starts_with("size: ") && size.contains(" scale "), "{size}");

    let killed = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .expect("run kill");
    assert!(killed.success());
    let mut child = guard.0.take().expect("child");
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().expect("wait") {
            break s;
        }
        if start.elapsed() > DEADLINE {
            let _ = child.kill();
            panic!("insider --gui did not exit after SIGTERM");
        }
        std::thread::sleep(POLL);
    };
    let stderr = child
        .stderr
        .take()
        .map(|mut e| {
            let mut s = String::new();
            let _ = std::io::Read::read_to_string(&mut e, &mut s);
            s
        })
        .unwrap_or_default();
    assert!(status.success(), "exit {status}; stderr:\n{stderr}");
    assert!(stderr.contains("insider: gui display appkit"), "stderr:\n{stderr}");
    let _ = std::fs::remove_dir_all(&home);
}
