# LoadOut

A task manager with an amber phosphor look, written in Rust. It runs in the terminal, and in a native
window on macOS, Linux and Windows.

![The Summary page](crates/loadout/tests/golden/summary.png)

- **Summary**: CPU, memory, disk and network at a glance, with the top processes by CPU and memory.
- **Performance**: CPU, memory, every disk and every network interface, with history graphs and device
  details.
- **Processes**: a sortable, filterable process table, as a list or a tree, with process actions.
- **Settings**: update speed, colours, glow, graph style, window transparency and blur.

The terminal UI is made for [kitty](https://sw.kovidgoyal.net/kitty/). It uses kitty's graphics,
keyboard and mouse protocols for smooth graphs and full input, and falls back to text graphs and plain
input in other terminals. The window (`--gui`) draws the same screen with the GPU (wgpu), and with the
CPU when no GPU is available. On Windows, the window is the only front end.

## Build

Rust 1.88 or later (edition 2024).

```sh
cargo build --release -p loadout
```

The binary is `target/release/loadout` (`loadout.exe` on Windows).

On Linux, the window needs the Wayland or X11 client libraries, which every desktop has.

## Use

```
loadout [--gui] [--page <slug>] [--demo[=still]] [--transparency <%>] [--blur <0-10>]
loadout --dump [--demo]
```

| Option | Effect |
|---|---|
| `--gui` | Open the window. This is the default when stdin is not a terminal (a menu, Spotlight, the Dock) and on Windows |
| `--page <slug>` | Start page: `summary`, `performance`, `processes` or `settings` |
| `--transparency <%>` | Window transparency, 0 to 70. Saved |
| `--blur <0-10>` | Blur of what shows through the window, where the window system can draw it. 0 is none. Saved |
| `--demo` | A made-up machine with live readings. The settings file is not read or written, and process actions do nothing |
| `--demo=still` | As `--demo`, held at its first frame |
| `--dump` | Print one sample as text and exit |

Keys: `1`–`4` or `Tab` change the page, `/` filters, `p` pauses, `+` and `-` change the update speed,
`t` changes the colour, `?` shows every key, `:` opens the command palette, `q` quits. The mouse
works everywhere.

Settings are saved in `<config dir>/loadout/settings.json`: `~/.config` on Linux,
`~/Library/Application Support` on macOS, `%APPDATA%` on Windows.

## Platforms

| Platform | Terminal UI | Window | Readings from |
|---|---|---|---|
| macOS | yes | Metal | Mach, sysctl, IOKit, libproc |
| Linux | yes | Vulkan or GL; Wayland and X11 | procfs, sysfs |
| Windows 10 and 11 | no | DirectX 12, Vulkan or GL | Win32, ntdll |

## Development

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

GPL-3.0-only. See [LICENSE](LICENSE).

The bundled JetBrains Mono font is under the SIL Open Font License
(`crates/loadout/assets/fonts/JetBrainsMono-OFL.txt`).
