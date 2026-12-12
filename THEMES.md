# Themes

LoadOut ships three themes and reads more from files. Pick one on the Settings page (the first row), with
`Ctrl+T`, or with `loadout --theme <name>`. The choice is saved. `t` cycles the display colour, a tint
applied over any theme (Color shows the theme as it is; Mono, Green, Amber, Blue, Red and Purple recolour it).

| Theme | Look |
|---|---|
| `phosphor` | Amber phosphor on dark brown. The default |
| `synthwave` | Neon magenta on deep purple, cyan second lines |
| `glacier` | Ice blue on deep navy, teal second lines |

## Theme files

A theme is a TOML file in the themes directory:

| OS | Directory |
|---|---|
| Linux | `~/.config/loadout/themes/` (or `$XDG_CONFIG_HOME/loadout/themes/`) |
| macOS | `~/Library/Application Support/loadout/themes/` |
| Windows | `%APPDATA%\loadout\themes\` |

The file name is the theme's name: `dusk.toml` is `loadout --theme dusk`. A file named like a built-in theme
replaces it. Themes are read at start; restart LoadOut after you change a file. A file that does not load is
left out, and the first error shows in the status bar.

```toml
# dusk.toml: glacier with a violet background and warm text
name = "Dusk"          # shown on the Settings page; default: the file name
inherit = "glacier"    # the theme this one starts from; default: phosphor

[colors]
shadow = "#1a1426"
base = "#221a33"
text = "#f0c8a0"
```

Every colour is `"#rrggbb"` or `"#rrggbbaa"`. A theme sets only the roles it changes; it takes the rest from
the theme it inherits. The built-in themes in [`crates/loadout/themes/`](crates/loadout/themes) set every base
role and are good starting points.

## Roles

### Base roles

| Role | Colours |
|---|---|
| `shadow` | The screen background: the terminal's default background while LoadOut runs (OSC 11), and the window's |
| `base` | Graph and meter backgrounds |
| `text` | Default text: the terminal's default foreground while LoadOut runs (OSC 10), and the window's |
| `title_top` | Big numbers, selected text, values that stand out; end-of-line graph markers |
| `title_light` | Values and panel text |
| `caption` | Labels, axis text; the graph grid (at 22 % alpha) |
| `bracket` | Borders and brackets; the graph frame |
| `ramp` | Six accent colours, dark to bright. `ramp[1]`: the selection bar. `ramp[4]`: accents and the first graph line. `ramp[0]`: dim text and unlit meter segments. `ramp[2]`: the first meter segment and the second line's glow |
| `sun_top` | Warnings; the bright end of each meter |
| `sun_bottom` | Third graph line |
| `glow` | Glow under the first graph line |
| `ridge` | Second graph line |
| `deep`, `title_bottom` | Kept for themes; not drawn at present |

### Drawing roles

Each of these is picked from the base roles when a theme leaves it out, so a theme that sets only base roles
stays consistent. Set one to override that choice.

| Role | Default | Colours |
|---|---|---|
| `graph_bg` | `base` | Graph background |
| `grid` | `caption` at 22 % alpha | Graph grid lines |
| `frame` | `bracket` | Graph frame |
| `series` | `[ramp[4], ridge, sun_bottom]` | Graph lines: first, second, third |
| `series_glow` | `[glow, ramp[2], sun_bottom]` | Glow under each graph line |
| `marker_fill` | `title_top` | End-of-line marker |
| `marker_outline` | `shadow` | End-of-line marker outline |
| `meter_lit_start` | `ramp[2]` | First lit meter segment |
| `meter_lit_end` | `sun_top` | Last lit meter segment |
| `meter_ghost` | follows the lit colour | Unlit meter segments |
| `meter_bg` | `base` | Meter background |

## Terminal colours

In the terminal LoadOut sets the default background and foreground to the theme's `shadow` and `text`
(OSC 11 and OSC 10) when the terminal reports its background colour, and puts both back on exit. Elsewhere it
paints the background itself. Text that LoadOut does not colour uses the terminal's default foreground, so
it follows the theme only where OSC 10 works.
