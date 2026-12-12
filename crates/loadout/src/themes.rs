//! Themes: the built-in ones and the user's, TOML files of colours by role.
//!
//! A theme file sets any of the roles in [`ROLES`] (`"#rrggbb"` or `"#rrggbbaa"`; `ramp` takes six,
//! `series` and `series_glow` three) and takes the rest from the theme it names in `inherit`
//! (default `phosphor`). User themes live in `<config dir>/loadout/themes/<name>.toml`; a user theme
//! with a built-in's name replaces it. THEMES.md describes the roles.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use loadout_render::{Rgba, ThemeRoles};

/// The default theme.
pub const DEFAULT: &str = "phosphor";

/// The built-in themes, in the order the Settings page offers them.
const BUILT_IN: [(&str, &str); 3] = [
    ("phosphor", include_str!("../themes/phosphor.toml")),
    ("synthwave", include_str!("../themes/synthwave.toml")),
    ("glacier", include_str!("../themes/glacier.toml")),
];

/// Every role a theme file may set.
pub const ROLES: [&str; 25] = [
    "base",
    "shadow",
    "deep",
    "ramp",
    "sun_top",
    "sun_bottom",
    "title_top",
    "title_light",
    "title_bottom",
    "glow",
    "ridge",
    "caption",
    "bracket",
    "text",
    "graph_bg",
    "grid",
    "frame",
    "series",
    "series_glow",
    "marker_fill",
    "marker_outline",
    "meter_lit_start",
    "meter_lit_end",
    "meter_ghost",
    "meter_bg",
];

/// One theme: its token (the file name), the name shown, its colours.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub id: String,
    pub name: String,
    pub roles: ThemeRoles,
}

/// The themes there are, built-in first, then the user's by id, and what went wrong loading them.
#[derive(Clone, Debug, Default)]
pub struct Registry {
    pub themes: Vec<Theme>,
    pub errors: Vec<String>,
}

impl Registry {
    /// The built-in themes and those in `dir` (none when `None`).
    pub fn load(dir: Option<&Path>) -> Self {
        let mut sources: BTreeMap<String, (String, Option<PathBuf>)> = BTreeMap::new();
        let mut order: Vec<String> = BUILT_IN.iter().map(|(id, _)| id.to_string()).collect();
        for (id, text) in BUILT_IN {
            sources.insert(id.into(), (text.into(), None));
        }
        let mut errors = Vec::new();
        if let Some(dir) = dir
            && let Ok(entries) = std::fs::read_dir(dir)
        {
            let mut files: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "toml"))
                .collect();
            files.sort();
            for path in files {
                let Some(id) = path.file_stem().and_then(|s| s.to_str()).map(str::to_lowercase) else {
                    continue;
                };
                match std::fs::read_to_string(&path) {
                    Ok(text) => {
                        if !order.contains(&id) {
                            order.push(id.clone());
                        }
                        sources.insert(id, (text, Some(path)));
                    }
                    Err(e) => errors.push(format!("theme {}: {e}", path.display())),
                }
            }
        }
        let mut reg = Registry {
            themes: Vec::new(),
            errors,
        };
        for id in order {
            let mut chain = Vec::new();
            match resolve(&id, &sources, &mut chain) {
                Ok((name, roles)) => reg.themes.push(Theme { id, name, roles }),
                Err(e) => {
                    let at = sources[&id].1.as_ref().map_or(id.clone(), |p| p.display().to_string());
                    reg.errors.push(format!("theme {at}: {e}"));
                }
            }
        }
        reg
    }

    /// The theme `id`, or the default when there is none by that id.
    pub fn get(&self, id: &str) -> &Theme {
        self.themes
            .iter()
            .find(|t| t.id == id)
            .or_else(|| self.themes.iter().find(|t| t.id == DEFAULT))
            .unwrap_or(&self.themes[0])
    }

    pub fn ids(&self) -> Vec<&str> {
        self.themes.iter().map(|t| t.id.as_str()).collect()
    }
}

/// `<config dir>/loadout/themes`.
pub fn user_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("loadout").join("themes"))
}

/// The themes of this process: the built-ins, and the user's unless `--demo` runs (which reads
/// nothing of the user's). Loaded once.
pub fn registry() -> &'static Registry {
    static REG: OnceLock<Registry> = OnceLock::new();
    REG.get_or_init(|| {
        // tests and --demo read nothing of the user's
        let dir = if cfg!(test) || crate::demo::active() {
            None
        } else {
            user_dir()
        };
        Registry::load(dir.as_deref())
    })
}

/// The roles of theme `id`, following its `inherit` chain; its display name.
fn resolve(
    id: &str,
    sources: &BTreeMap<String, (String, Option<PathBuf>)>,
    chain: &mut Vec<String>,
) -> Result<(String, ThemeRoles), String> {
    if chain.iter().any(|c| c == id) {
        chain.push(id.into());
        return Err(format!("inherit loops: {}", chain.join(" → ")));
    }
    chain.push(id.into());
    let (text, _) = sources
        .get(id)
        .ok_or_else(|| format!("inherits {id:?}, which does not exist"))?;
    let table: toml::Table = text.parse().map_err(|e: toml::de::Error| e.message().to_string())?;
    let name = match table.get("name") {
        Some(toml::Value::String(s)) => s.clone(),
        Some(_) => return Err("name: not a string".into()),
        None => title_case(id),
    };
    let parent = match table.get("inherit") {
        Some(toml::Value::String(p)) => Some(p.to_lowercase()),
        Some(_) => return Err("inherit: not a string".into()),
        // phosphor is complete; every other theme starts from it
        None => (id != DEFAULT).then(|| DEFAULT.to_string()),
    };
    let mut roles = match parent {
        Some(p) => resolve(&p, sources, chain)?.1,
        None => ThemeRoles::phosphor(),
    };
    let colors = match table.get("colors") {
        Some(toml::Value::Table(t)) => t.clone(),
        Some(_) => return Err("colors: not a table".into()),
        None => toml::Table::new(),
    };
    for key in table.keys() {
        if !matches!(key.as_str(), "name" | "inherit" | "colors") {
            return Err(format!("unknown key {key:?} (name, inherit and [colors] are allowed)"));
        }
    }
    for (key, value) in &colors {
        apply(&mut roles, key, value).map_err(|e| format!("colors.{key}: {e}"))?;
    }
    Ok((name, roles))
}

fn apply(r: &mut ThemeRoles, key: &str, v: &toml::Value) -> Result<(), String> {
    let one = || color(v);
    match key {
        "base" => r.base = one()?,
        "shadow" => r.shadow = one()?,
        "deep" => r.deep = one()?,
        "ramp" => r.ramp = colors::<6>(v)?,
        "sun_top" => r.sun_top = one()?,
        "sun_bottom" => r.sun_bottom = one()?,
        "title_top" => r.title_top = one()?,
        "title_light" => r.title_light = one()?,
        "title_bottom" => r.title_bottom = one()?,
        "glow" => r.glow = one()?,
        "ridge" => r.ridge = one()?,
        "caption" => r.caption = one()?,
        "bracket" => r.bracket = one()?,
        "text" => r.text = one()?,
        "graph_bg" => r.graph_bg = Some(one()?),
        "grid" => r.grid = Some(one()?),
        "frame" => r.frame = Some(one()?),
        "series" => r.series = Some(colors::<3>(v)?),
        "series_glow" => r.series_glow = Some(colors::<3>(v)?),
        "marker_fill" => r.marker_fill = Some(one()?),
        "marker_outline" => r.marker_outline = Some(one()?),
        "meter_lit_start" => r.meter_lit_start = Some(one()?),
        "meter_lit_end" => r.meter_lit_end = Some(one()?),
        "meter_ghost" => r.meter_ghost = Some(one()?),
        "meter_bg" => r.meter_bg = Some(one()?),
        _ => return Err(format!("not a role (one of: {})", ROLES.join(", "))),
    }
    Ok(())
}

/// `"#rrggbb"` or `"#rrggbbaa"`.
pub fn parse_color(s: &str) -> Option<Rgba> {
    let h = s.strip_prefix('#')?;
    if !matches!(h.len(), 6 | 8) || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    let c = Rgba::rgb8(byte(0)?, byte(2)?, byte(4)?);
    Some(if h.len() == 8 {
        c.with_alpha(f32::from(byte(6)?) / 255.0)
    } else {
        c
    })
}

fn color(v: &toml::Value) -> Result<Rgba, String> {
    match v {
        toml::Value::String(s) => parse_color(s).ok_or_else(|| format!("{s:?} is not #rrggbb or #rrggbbaa")),
        _ => Err("not a colour string".into()),
    }
}

fn colors<const N: usize>(v: &toml::Value) -> Result<[Rgba; N], String> {
    let toml::Value::Array(a) = v else {
        return Err(format!("not a list of {N} colours"));
    };
    if a.len() != N {
        return Err(format!("{} colours, {N} wanted", a.len()));
    }
    let mut out = [Rgba::rgb(0.0, 0.0, 0.0); N];
    for (o, v) in out.iter_mut().zip(a) {
        *o = color(v)?;
    }
    Ok(out)
}

fn title_case(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use loadout_render::Palette;

    fn dir_with(files: &[(&str, &str)]) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "loadout-themes-{}-{}",
            std::process::id(),
            files.first().map_or("none", |f| f.0)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for (name, text) in files {
            std::fs::write(d.join(name), text).unwrap();
        }
        d
    }

    #[test]
    fn built_in_phosphor_is_the_default_palette() {
        let reg = Registry::load(None);
        assert!(reg.errors.is_empty(), "{:?}", reg.errors);
        assert_eq!(Palette::from_roles(&reg.get("phosphor").roles), Palette::phosphor());
        assert_eq!(reg.ids(), ["phosphor", "synthwave", "glacier"]);
    }

    #[test]
    fn every_built_in_theme_sets_every_base_role() {
        // a built-in may not lean on phosphor for a colour by accident
        for (id, text) in BUILT_IN {
            let t: toml::Table = text.parse().unwrap();
            let c = t["colors"].as_table().unwrap();
            for role in &ROLES[..14] {
                assert!(c.contains_key(*role), "{id}: {role} missing");
            }
        }
    }

    #[test]
    fn unknown_id_falls_back_to_the_default() {
        assert_eq!(Registry::load(None).get("nope").id, "phosphor");
    }

    #[test]
    fn user_theme_inherits_and_overrides() {
        let d = dir_with(&[
            (
                "mine.toml",
                "name = \"Mine\"\ninherit = \"glacier\"\n[colors]\nbase = \"#010203\"\n",
            ),
            ("Phosphor.toml", "[colors]\ntext = \"#ffffff\"\n"),
        ]);
        let reg = Registry::load(Some(&d));
        assert!(reg.errors.is_empty(), "{:?}", reg.errors);
        let mine = reg.get("mine");
        assert_eq!(mine.name, "Mine");
        assert_eq!(mine.roles.base, Rgba::rgb8(1, 2, 3));
        assert_eq!(mine.roles.ramp, reg.get("glacier").roles.ramp);
        // a user file named like a built-in replaces it
        assert_eq!(reg.get("phosphor").roles.text, Rgba::rgb8(255, 255, 255));
        assert_eq!(reg.ids(), ["phosphor", "synthwave", "glacier", "mine"]);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn bad_themes_are_reported_and_left_out() {
        let d = dir_with(&[
            ("a-loop.toml", "inherit = \"b-loop\"\n"),
            ("b-loop.toml", "inherit = \"a-loop\"\n"),
            ("badcolor.toml", "[colors]\nbase = \"red\"\n"),
            ("badkey.toml", "[colors]\nbackground = \"#000000\"\n"),
            ("badramp.toml", "[colors]\nramp = [\"#000000\"]\n"),
            ("orphan.toml", "inherit = \"missing\"\n"),
            ("syntax.toml", "[colors\n"),
            ("top.toml", "colours = 1\n"),
        ]);
        let reg = Registry::load(Some(&d));
        assert_eq!(reg.ids(), ["phosphor", "synthwave", "glacier"]);
        let all = reg.errors.join("\n");
        for want in [
            "inherit loops",
            "\"red\" is not #rrggbb",
            "colors.background: not a role",
            "1 colours, 6 wanted",
            "inherits \"missing\"",
            "syntax.toml",
            "unknown key \"colours\"",
        ] {
            assert!(all.contains(want), "{want:?} not in\n{all}");
        }
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn colours_parse() {
        assert_eq!(parse_color("#ff8000"), Some(Rgba::rgb8(255, 128, 0)));
        assert_eq!(parse_color("#ff800080").map(|c| c.to_rgba8()), Some([255, 128, 0, 128]));
        for bad in ["ff8000", "#ff80", "#gg8000", "#ff8000801", ""] {
            assert_eq!(parse_color(bad), None, "{bad}");
        }
    }
}
