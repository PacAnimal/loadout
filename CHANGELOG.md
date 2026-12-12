# Changelog

## v0.1.0

The first release.

- Summary, Performance, Processes and Settings pages: CPU, memory, every disk and network interface, with
  history graphs, meters and device details; a sortable, filterable process list and tree with process
  actions.
- Terminal UI for kitty (graphics, keyboard, pixel mouse, text sizing, synchronized output), with text
  graphs and plain input in other terminals; macOS and Linux.
- Native window (`--gui`) on macOS, Linux (Wayland and X11) and Windows 10 and 11: GPU rendering with wgpu,
  CPU fallback, window transparency and blur where the window system draws it.
- Themes: `phosphor` (the default), `synthwave` and `glacier`, and user theme files in TOML that inherit
  from another theme (THEMES.md). Display colour tints over any theme.
- `--demo` and `--demo=still`: a made-up machine, for screenshots and tests.
