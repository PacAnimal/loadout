# LoadOut

A retro task manager, written in Rust. It runs in the terminal, and in a native window on macOS, Linux
and Windows. Amber phosphor by default, and themeable down to every colour.

The terminal UI and the window are the same app, and they look the same:

<table>
<tr>
<td><img src="screenshots/terminal-summary.png" alt="LoadOut in kitty, the Summary page"></td>
<td><img src="screenshots/window-summary.png" alt="LoadOut's own window, the Summary page"></td>
</tr>
<tr>
<td align="center"><code>loadout</code> in kitty</td>
<td align="center"><code>loadout --gui</code>, its own window</td>
</tr>
</table>

The window draws the terminal's cell grid with kitty's font metrics, text shaping and glyph blending, so
nothing changes when you move between them. A parity test holds it to that: it runs both side by side on
macOS and on Linux (sway, at scale 1 and 2) and compares every page, cell by cell and pixel by pixel.

<table>
<tr>
<td><img src="crates/loadout/tests/golden/summary.png" alt="The Summary page in the phosphor theme"></td>
<td><img src="crates/loadout/tests/golden/summary-synthwave.png" alt="The Summary page in the synthwave theme"></td>
<td><img src="crates/loadout/tests/golden/performance-glacier.png" alt="The Performance page in the glacier theme"></td>
</tr>
<tr>
<td align="center"><code>phosphor</code> (default)</td>
<td align="center"><code>--theme synthwave</code></td>
<td align="center"><code>--theme glacier</code></td>
</tr>
</table>

- **Summary**: CPU, memory, disk and network at a glance, with the top processes by CPU and memory.
- **Performance**: CPU, memory, every disk and every network interface, with history graphs and device
  details.
- **Processes**: a sortable, filterable process table, as a list or a tree, with process actions.
- **Settings**: theme, update speed, colours, glow, graph style, window transparency and blur.

<table>
<tr>
<td><img src="crates/loadout/tests/golden/processes.png" alt="The Processes page"></td>
<td><img src="crates/loadout/tests/golden/settings.png" alt="The Settings page"></td>
</tr>
</table>

The terminal UI is made for [kitty](https://sw.kovidgoyal.net/kitty/). It uses kitty's graphics,
keyboard and mouse protocols for smooth graphs and full input, and falls back to text graphs and plain
input in other terminals. The window (`--gui`) draws the same screen with the GPU (wgpu), and with the
CPU when no GPU is available. On Windows, the window is the only front end.

## Install

[Releases](https://github.com/PacAnimal/loadout/releases) have an archive for each platform:

- **macOS** (Apple silicon and Intel): unzip and move `LoadOut.app` to Applications. It is not notarized:
  the first time, right-click it and choose Open. For the terminal UI, link its binary into your PATH:
  `ln -s /Applications/LoadOut.app/Contents/MacOS/loadout ~/bin/loadout`.
- **Linux** (x86_64, glibc 2.35 or later): unpack and run `./install`. It puts `loadout` in `~/.local/bin`
  and adds LoadOut to the application menu. `./install --remove` takes it away.
- **Windows** 10 and 11 (x86_64): unzip and run `loadout.exe`.

The archives also hold the built-in themes as files, to start your own from.

## Build

Rust 1.89 or later (edition 2024).

```sh
cargo build --release -p loadout
```

The binary is `target/release/loadout` (`loadout.exe` on Windows).

On Linux, the window needs the Wayland or X11 client libraries, which every desktop has.

## Use

```
loadout [--gui] [--page <slug>] [--theme <name>] [--demo[=still]] [--transparency <%>] [--blur <0-10>]
loadout --dump [--demo]
```

| Option | Effect |
|---|---|
| `--gui` | Open the window. This is the default when stdin is not a terminal (a menu, Spotlight, the Dock) and on Windows |
| `--page <slug>` | Start page: `summary`, `performance`, `processes` or `settings` |
| `--theme <name>` | `phosphor`, `synthwave`, `glacier`, or a theme file's name. Saved |
| `--transparency <%>` | Window transparency, 0 to 70. Saved |
| `--blur <0-10>` | Blur of what shows through the window, where the window system can draw it. 0 is none. Saved |
| `--demo` | A made-up machine with live readings. The settings file is not read or written, and process actions do nothing |
| `--demo=still` | As `--demo`, held at its first frame |
| `--dump` | Print one sample as text and exit |

Keys: `1`–`4` or `Tab` change the page, `/` filters, `p` pauses, `+` and `-` change the update speed,
`Ctrl+T` changes the theme, `t` the display colour, `?` shows every key, `:` opens the command palette, `q` quits. The mouse
works everywhere.

Settings are saved in `<config dir>/loadout/settings.json`: `~/.config` on Linux,
`~/Library/Application Support` on macOS, `%APPDATA%` on Windows.

## Themes

Three themes are built in: `phosphor` (the default), `synthwave` and `glacier`. A theme file is a few lines
of TOML in `<config dir>/loadout/themes/`. It sets the colours it changes and inherits the rest from another
theme:

```toml
# ~/.config/loadout/themes/dusk.toml
inherit = "glacier"

[colors]
shadow = "#1a1426"
text = "#f0c8a0"
```

Every colour role, and what it paints, is in [THEMES.md](THEMES.md). On top of any theme, the display colour
(`t`) tints the screen mono, green, amber, blue, red or purple.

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
