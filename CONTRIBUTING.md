# Contributing to LoadOut

LoadOut is a retro (amber phosphor) task manager for the terminal, written in Rust. Keyboard first, mouse supported,
built for the **Kitty** terminal (graphics, keyboard, text sizing, pixel mouse, synchronized output,
OSC 8/22/52/99), with graceful fallbacks elsewhere. `loadout --gui` opens the same app in a native window
(the only front end on Windows).

v0.1: macOS, Linux and Windows (GUI only). Never put OS assumptions outside `loadout-providers` and the front ends.

## Layout

| Crate | Holds |
|---|---|
| `crates/loadout-core` | No OS calls. Value states, snapshot, history series, shared arithmetic, process model, provider trait, sampling engine |
| `crates/loadout-render` | No UI framework. Graph clock, time→x, path construction, segment geometry, VFD colours, number formatting, tiny-skia rasteriser → RGBA |
| `crates/loadout-kitty` | Terminal capability detection, Kitty protocols, raw input parser, fallbacks |
| `crates/loadout-providers` | `Provider` implementations: `macos/`, `linux/` (procfs/sysfs), `windows/` (Win32/ntdll, helpers in `windows/win.rs`), `demo.rs` (made-up, deterministic readings for `--demo`); shared POSIX helpers in `unix.rs`, collector health in `health.rs`, action identity check in `identity.rs` |
| `crates/loadout` | The binary: ratatui, keymap, pages, theme, `themes.rs` (the built-in themes in `themes/*.toml` and the user's theme files, THEMES.md), settings; `tui.rs` (Kitty) and `gui/` (winit; `gpu/` = wgpu renderer: Metal or Vulkan first (Windows: DX12 on a DirectComposition swapchain, the only one that composites `windowOpacity`, then Vulkan), GL last, graph warp in a shader; softbuffer + `paint` = the CPU painter and fallback; `font`, `input`, `screen`, `golden` + GPU-vs-CPU tests; `titlebar` = macOS system title bar on a translucent window; `backdrop/` = `windowBlur`, the window system's blur behind the window, asked for only where the system draws it (macOS: a radius; Windows 11: acrylic, when `UISettings.AdvancedEffectsEnabled` and only while the window has the focus, as Windows draws every blur backdrop solid behind an inactive window; `linux.rs`: ext-background-effect-v1, KWin's Wayland blur through winit, KWin's X11 property, on or off), else the window stays translucent; `placement` = the window's place per monitor configuration, settings `windowPlacements`; `vsync` = macOS CADisplayLink pacing, so presents never block the main thread) front ends over `session.rs`; `demo.rs` (`--demo`); `examples/parity.rs` (the kitty-vs-GUI pixel compare); `examples/pattern.rs` + `examples/blurcheck.rs` (the blur tests' backdrop window and their verdict, with a self-check); `assets/icon/` (the app icon: `.icns` for the macOS bundle, `.ico` linked into the exe by `build.rs` through embed-resource, PNGs for the window and Linux menus) |
| `testing/linux` | Debian test image (kitty, Xvfb, openbox, sway, KWin, GNOME, lavapipe), `cargo.sh` (cargo in that image), `lib.sh` (desktops: `x11` = Xvfb + openbox; `sway`, `kwin`, `gnome` = nested on Xvfb, native Wayland; `hyprland`, `kwin-drm` = on the VM's KMS device, `kwin-drm` with Xwayland and shots by ffmpeg kmsgrab), `e2e.sh` (loadout driven in kitty), `gui-e2e.sh` (`loadout --gui`), `parity.sh` (kitty TUI vs GUI, pixel by pixel, on sway at scale 1 and 2), `blur.sh` (`windowBlur` over the pattern, judged by blurcheck: blurred where the desktop offers it, else unchanged and translucent) |
| `testing/kitty` | `reference/` (the reference kitty config, a macOS one, kept as it is), `parity-overlay.conf` (Linux) and `mac-overlay.conf` (test-only lines, each with its reason) |
| `testing/mac` | `parity.sh` (kitty with the reference config against the GUI, as windows on the Mac), `blur.sh` (`windowBlur` over the pattern, judged off the screen), `settings.sh` (the Settings page's step arrows, clicked), `windows.swift` (window ids for `screencapture -l`, pointer parking, clicks) |
| `testing/vm` | `hyprland.sh` (Ubuntu arm64 VM under QEMU/HVF on an arm64 Mac, runs `gui-e2e.sh hyprland`, `blur.sh hyprland` and `blur.sh kwin-drm` inside), `lit.py` (lit-pixel fraction of a screenshot) |
| `testing/windows` | PowerShell 7 on the box: `lane.ps1` (checks on the box), `gui-smoke.ps1` + `launch.ps1` + `run.cmd` + `agent.ps1` (the GUI in the desktop user's session, moved to the console first (tscon): a GPU run, a forced-fallback run, a CPU-from-the-start run, a run clicking the Settings arrows, and two blur runs over the pattern judged by blurcheck; `agent.ps1` captures the window and the desktop behind it, clicks and closes it), `check-shot.ps1` (size and non-blank check of a PNG) |

## Checks

All must pass before anything is called done:

```
./run-tests.sh          # mac, linux, hyprland, then windows; or `./run-tests.sh mac|linux|hyprland|windows`
```

The mac and hyprland lanes run on a Mac: on this machine when it is one, otherwise on the Mac that
`LOADOUT_MAC_TEST_HOST` names (an ssh host; the tree is copied to `~/.cache/loadout-test/src` there, and the
mac lane runs in a new kitty window on its desktop, since only a GUI app can have the Screen Recording
permission). Unset on another OS, both are a clean skip.

The windows lane needs `LOADOUT_WINDOWS_TEST_HOST` (an ssh host whose shell is PowerShell 7) and
`LOADOUT_WINDOWS_TEST_DESKTOP_USER` (the account whose session shows the GUI); without the host it is a clean
skip. Its GUI runs need that session on the box's console, unlocked, with no Remote Desktop client attached
(Windows draws no blur over RDP). With `LOADOUT_WINDOWS_VIEWER` (a remote desktop viewer command with `list`,
`start <name>` and `stop <name>`) the lane signs the session in through that viewer (unlocking it) and stops the
viewer; gui-smoke.ps1 moves the session to the console (tscon) and disconnects it again when done (tsdiscon), and
the lane leaves the viewer running or stopped as it found it.

- `mac`: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`,
  then `testing/mac/parity.sh`, `testing/mac/blur.sh` and `testing/mac/settings.sh` (need an unlocked screen, kitty at `/Applications/kitty.app` or `KITTY=`, Screen
  Recording for the terminal, `swiftc`; builds loadout and the parity example in release; skipped with a note when
  locked, as the GPU window tests).
- `linux` (Docker): clippy (also for `x86_64-pc-windows-gnu`) and tests in the container, then the kitty TUI and the
  GUI e2e, each on X11 and on native Wayland (sway), driven by keyboard and mouse, and the parity test. Screenshots
  land in `test-output/<UTC stamp>-linux/`.
- Parity: the GUI must look like the TUI in kitty with `testing/kitty/reference`. `testing/mac/parity.sh` runs both on
  the Mac with that config unchanged (`mac-overlay.conf` only sizes the window and enables remote control), captures
  each window (`screencapture -l`, converted to sRGB, title bar compared too); `testing/linux/parity.sh` does the same
  on sway at scale 1 and 2 with kitty 0.49.2 from its release (the reference config's version; `parity-overlay.conf` maps the
  Mac's 72 dpi points to Linux's 96). Both use `--demo=still` over a #00ff00 backdrop, and `examples/parity.rs` compares geometry, every cell, transparency,
  graphs and the GUI's own shot (it self-checks that shifted, opaque and wider copies fail). The GUI follows kitty:
  JetBrains Mono 14 px, kitty's cell metrics per OS (`font::kitty_cell`: CoreText on macOS, FreeType elsewhere;
  goldens pin CoreText), text shaped with rustybuzz as kitty shapes it (JetBrains Mono's contextual alternates),
  the grid centred in the padding, the theme base as default background (the TUI sets it with
  OSC 11), `windowOpacity` (kitty's `background_opacity`), glyphs composited in linear light with kitty's
  `text_composition_strategy` (`paint::text_coverage`), OSC 66 text in the scaled size's own cell and regular face,
  links without underline, box lines of 0.75/1.5 pt rounded up; macOS: premultiplied alpha whatever wgpu calls the
  mode, and a near-clear window background so the system title bar stays (`gui/titlebar.rs`).
- `hyprland` (arm64 Mac host only, else skipped): `testing/vm/hyprland.sh` boots Ubuntu 26.04 arm64 under QEMU + hvf
  (virtio GPU = KMS, image and package layer cached in `~/.cache/loadout-vm`), copies in `testing/linux/lib.sh`,
  `testing/linux/gui-e2e.sh`, `testing/linux/blur.sh`, `testing/vm/lit.py` and the pattern and blurcheck examples,
  and runs `gui-e2e.sh hyprland` there (the GUI e2e on Hyprland: wtype, hyprctl, wlrctl, grim), then `blur.sh` on
  Hyprland and on KWin (`kwin-drm`, OpenGL compositing on the KMS device, its blur effect switched on in the
  session's kwinrc as a hardware renderer would have it), as a Wayland and an X11 client. Artifacts in
  `test-output/<UTC stamp>-hyprland/`.
- `windows` (ssh to the box, PowerShell 7 as SYSTEM, every remote command a base64 `pwsh -EncodedCommand`, MSVC Rust in `C:\rust`): syncs the tree, clippy, test, build,
  `--dump`, then the GUI smoke test in the desktop user's session.
- Linux-only code cannot be checked on a Mac: use `testing/linux/cargo.sh clippy …` / `… test …`.
- `loadout --demo` (made-up readings, history prefilled, held clock) and `--demo=still` (one frame forever) never
  touch the OS or the settings file; `--dump --demo` is byte-identical across runs.
- Provider invariants run against the real machine (`macos/tests.rs`, `linux/tests.rs`); `crates/loadout/tests/dump.rs`
  runs `loadout --dump` on either OS.
- GUI: `gui/golden.rs` compares painted pages with `crates/loadout/tests/golden/*.png` (`LOADOUT_BLESS=1` rewrites);
  `tests/gui_smoke.rs` (macOS) opens the window. `LOADOUT_GUI_DUMP=<path>` writes each presented frame as text.
  The dump's `renderer:` line says `gpu <backend> <adapter>` or `cpu`, `transparent:` whether the window shows
  `windowOpacity`, `blur:` `available, level <set>, shown <shown>` or `unavailable` (every GUI lane checks it against the desktop), `images:` the cells the graph images cover; every GUI lane asserts the GPU. `LOADOUT_GUI_RENDERER=cpu|gpu`
  forces a renderer (forced `gpu` errors instead of falling back), `LOADOUT_GUI_FAIL_GPU_AFTER=<n>` destroys the device after n frames.
  `LOADOUT_GUI_SHOT=<path.png>`: while `<path.png>.req` exists, the next presented frame is written to `<path.png>`;
  while `<path.png>.hold` exists nothing new is presented (requests are served from the frame on screen)
  (RGB, or straight RGBA when translucent; physical px) and the request is deleted; for screenshots where the OS can't capture (disconnected RDP). It shows
  what loadout drew; on Windows the window capture `window.png` checks what reached the screen.

## CI and releases

`.github/workflows/test.yml` runs on every push: `cargo fmt`, `ci/shellcheck` (shellcheck pinned), `cargo deny`
(`deny.toml`), a build on the `rust-version` toolchain, `./run-tests.sh linux`, and clippy, tests and `--dump` on
macOS and Windows runners. The mac, hyprland and windows lanes of `run-tests.sh` (real desktops, real screens)
run only locally.

A release is a `v<version>` tag on a commit whose tests passed, with that version in `Cargo.toml` and a
`## v<version>` section in `CHANGELOG.md` (the release notes). `release.yml` builds the archives: Linux
(`packaging/linux/`: an install script and the menu entry), macOS (a universal `LoadOut.app` from
`packaging/macos/Info.plist`, ad-hoc signed) and Windows.

## Screenshots

The README's terminal/window pair (`screenshots/`) comes from a mac parity run:
`screenshots/make test-output/<stamp>-mac/parity` (after `./run-tests.sh mac`). The theme and page pictures are
the goldens in `crates/loadout/tests/golden/`.

## Style

- Edition 2024. Lines up to 120 chars (`rustfmt.toml`).
- Short lowercase single-line comments; doc comments only where the name does not say it.
- Pure logic lives in `loadout-core` / `loadout-render` and is unit-tested there.
