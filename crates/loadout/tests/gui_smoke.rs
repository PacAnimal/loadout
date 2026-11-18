//! Opens the real window (`loadout --gui`) on macOS, waits for the frame dump to show the app, then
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

/// The dump once it shows `display: appkit`, a renderer line starting with `renderer`, at least
/// `frames` presented frames and the summary page.
fn ready(path: &Path, renderer: &str, frames: u64) -> Option<String> {
    let dump = std::fs::read_to_string(path).ok()?;
    let ok = dump.lines().next() == Some("display: appkit")
        && dump.lines().nth(1).is_some_and(|l| l.starts_with(renderer))
        && frame_number(&dump).is_some_and(|n| n >= frames)
        && dump.contains("LOADOUT")
        && dump.contains("SUMMARY");
    ok.then_some(dump)
}

/// How one GUI run is set up and what it must show.
struct Run<'a> {
    name: &'a str,
    env: &'a [(&'a str, &'a str)],
    /// the dump's renderer line starts with this once ready
    renderer: &'a str,
    frames: u64,
    /// take a screenshot and require it to be non-blank
    shot: bool,
    /// a line stderr must contain besides the display line
    stderr: Option<&'a str>,
}

/// True when `ioreg` reports the console session locked; false when it does not or can't be read.
fn screen_locked() -> bool {
    let Ok(out) = Command::new("/usr/sbin/ioreg").args(["-n", "Root", "-d1"]).output() else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    ["\"CGSSessionScreenIsLocked\"", "\"IOConsoleLocked\""]
        .iter()
        .any(|key| says_yes(&text, key))
}

/// Some `key ?= ?Yes` in `text` (the same match as run-tests.sh's regex).
fn says_yes(text: &str, key: &str) -> bool {
    text.match_indices(key).any(|(i, _)| {
        let rest = &text[i + key.len()..];
        let rest = rest.strip_prefix(' ').unwrap_or(rest);
        rest.strip_prefix('=')
            .map(|r| r.strip_prefix(' ').unwrap_or(r))
            .is_some_and(|r| r.starts_with("Yes"))
    })
}

/// Metal hands out no drawables to a locked console, so a GPU window never presents there: skips
/// when `LOADOUT_ALLOW_LOCKED_SKIP=1`, fails otherwise (a captured skip would look like a pass).
fn skip_gpu_when_locked() -> bool {
    if !screen_locked() {
        return false;
    }
    assert!(
        std::env::var("LOADOUT_ALLOW_LOCKED_SKIP").as_deref() == Ok("1"),
        "the macOS screen is locked; unlock it, or set LOADOUT_ALLOW_LOCKED_SKIP=1 to skip the GPU window tests"
    );
    eprintln!("skipped: the macOS screen is locked (Metal presents nothing to a locked console)");
    true
}

#[test]
fn gui_opens_draws_and_exits_on_sigterm() {
    if skip_gpu_when_locked() {
        return;
    }
    // graphics-accelerated on the Mac by default: wgpu on Metal
    run_gui(&Run {
        name: "auto",
        env: &[],
        renderer: "renderer: gpu Metal ",
        frames: 2,
        shot: true,
        stderr: None,
    });
}

#[test]
fn forced_cpu_renderer_still_draws() {
    run_gui(&Run {
        name: "cpu",
        env: &[("LOADOUT_GUI_RENDERER", "cpu")],
        renderer: "renderer: cpu",
        frames: 2,
        shot: true,
        stderr: None,
    });
}

#[test]
fn a_gpu_lost_at_runtime_falls_back_to_the_cpu_painter() {
    if skip_gpu_when_locked() {
        return;
    }
    // the device is destroyed after three frames on Metal: the same window goes on with the CPU
    // painter (softbuffer), keeps presenting, and its screenshots are the CPU canvas
    run_gui(&Run {
        name: "fail",
        env: &[("LOADOUT_GUI_FAIL_GPU_AFTER", "3")],
        renderer: "renderer: cpu",
        frames: 5,
        shot: true,
        stderr: Some("loadout: gui renderer cpu (gpu device lost"),
    });
}

/// Writes a screenshot request next to `dump` and waits for the PNG; true when some pixel differs
/// from the first (the frame is not blank).
fn shot_is_lit(dir: &Path, child: &mut Child) -> bool {
    let shot = dir.join("shot.png");
    let req = dir.join("shot.png.req");
    std::fs::write(&req, "").expect("request a shot");
    let start = Instant::now();
    while req.exists() || !shot.exists() {
        assert!(start.elapsed() < DEADLINE, "no screenshot within {DEADLINE:?}");
        if let Some(status) = child.try_wait().ok().flatten() {
            panic!("loadout --gui exited with {status} before the screenshot");
        }
        std::thread::sleep(POLL);
    }
    let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&shot).expect("shot")));
    let mut reader = dec.read_info().expect("png header");
    let mut buf = vec![0; reader.output_buffer_size().unwrap_or(0)];
    let info = reader.next_frame(&mut buf).expect("png data");
    let px = info.color_type.samples();
    let data = &buf[..info.buffer_size()];
    let first = &data[..px];
    data.chunks(px).any(|p| p != first)
}

/// Runs the GUI as `run` says until its dump is ready, checks it, then stops it with SIGTERM.
fn run_gui(run: &Run<'_>) {
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("gui-home-{}-{}", std::process::id(), run.name));
    std::fs::create_dir_all(&home).expect("create temp home");
    let dump = home.join("dump.txt");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_loadout"));
    for (k, v) in run.env {
        cmd.env(k, v);
    }
    let child = cmd
        .arg("--gui")
        .env("LOADOUT_GUI_SHOT", home.join("shot.png"))
        .env("LOADOUT_GUI_DUMP", &dump)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn loadout --gui");
    let mut guard = Guard(Some(child));
    let pid = guard.0.as_ref().map(Child::id).unwrap_or_default();

    let start = Instant::now();
    let text = loop {
        if let Some(t) = ready(&dump, run.renderer, run.frames) {
            break t;
        }
        if let Some(status) = guard.0.as_mut().and_then(|c| c.try_wait().ok().flatten()) {
            panic!("loadout --gui exited early with {status}");
        }
        let last = std::fs::read_to_string(&dump).unwrap_or_default();
        assert!(
            start.elapsed() < DEADLINE,
            "no ready dump within {DEADLINE:?}; last:\n{last}"
        );
        std::thread::sleep(POLL);
    };
    let size = text.lines().find(|l| l.starts_with("size: ")).unwrap_or_default();
    assert!(size.starts_with("size: ") && size.contains(" scale "), "{size}");
    if run.shot {
        let child = guard.0.as_mut().expect("child");
        assert!(shot_is_lit(&home, child), "{}: the screenshot is blank", run.name);
    }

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
            panic!("loadout --gui did not exit after SIGTERM");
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
    assert!(stderr.contains("loadout: gui display appkit"), "stderr:\n{stderr}");
    if let Some(line) = run.stderr {
        assert!(stderr.contains(line), "stderr lacks {line:?}:\n{stderr}");
    }
    let _ = std::fs::remove_dir_all(&home);
}
