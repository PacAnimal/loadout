//! Persisted settings: `<config_dir>/loadout/settings.json`.
//! Load and save rules

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use loadout_core::UpdateSpeed;
use serde_json::{Map, Value as Json};

pub const SCHEMA_VERSION: u64 = 12;

/// Lowest `windowOpacity` in percent: the most transparent the window gets.
pub const MIN_WINDOW_OPACITY: u32 = 30;
/// Highest `windowBlur` level.
pub const MAX_WINDOW_BLUR: u32 = 10;
pub const SIZE_LIMIT: u64 = 1_048_576;

pub const DISPLAY_MODES: [&str; 7] = ["color", "mono", "green", "amber", "blue", "red", "purple"];
pub const DEFAULT_PAGES: [&str; 8] = [
    "summary",
    "processes",
    "performance",
    "appHistory",
    "startup",
    "users",
    "details",
    "services",
];
pub const SORT_COLUMNS: [&str; 10] = [
    "pid",
    "name",
    "user",
    "status",
    "cpu",
    "memory",
    "diskRead",
    "diskWrite",
    "threads",
    "cpuTime",
];
pub const FRAME_RATES: [u32; 4] = [0, 15, 30, 60];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TemperatureUnit {
    #[default]
    Celsius,
    Fahrenheit,
}

impl TemperatureUnit {
    pub fn token(self) -> &'static str {
        match self {
            Self::Celsius => "celsius",
            Self::Fahrenheit => "fahrenheit",
        }
    }

    fn from_token(s: &str) -> Option<Self> {
        match s {
            "celsius" => Some(Self::Celsius),
            "fahrenheit" => Some(Self::Fahrenheit),
            _ => None,
        }
    }

    pub fn render(self) -> loadout_render::format::TemperatureUnit {
        match self {
            Self::Celsius => loadout_render::format::TemperatureUnit::Celsius,
            Self::Fahrenheit => loadout_render::format::TemperatureUnit::Fahrenheit,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThroughputUnit {
    #[default]
    Bytes,
    Bits,
}

impl ThroughputUnit {
    pub fn token(self) -> &'static str {
        match self {
            Self::Bytes => "bytesPerSecond",
            Self::Bits => "bitsPerSecond",
        }
    }

    fn from_token(s: &str) -> Option<Self> {
        match s {
            "bytesPerSecond" => Some(Self::Bytes),
            "bitsPerSecond" => Some(Self::Bits),
            _ => None,
        }
    }
}

/// How often a scrolling graph's shown image may change between samples.
/// `graphScrollMode` bounds what the CPU spends on scrolling: Kitty
/// uploads and the GUI's CPU painter. The GUI's GPU renderer warps on the GPU and shows every
/// visible step whatever this says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GraphScroll {
    /// at most [`GraphScroll::EFFICIENT_PER_SEC`] new images per second
    #[default]
    Efficient,
    /// every visible clock step
    Smooth,
}

impl GraphScroll {
    /// Cap of [`GraphScroll::Efficient`]: new graph images per second.
    pub const EFFICIENT_PER_SEC: u32 = 20;

    pub fn token(self) -> &'static str {
        match self {
            Self::Efficient => "efficient",
            Self::Smooth => "smooth",
        }
    }

    fn from_token(s: &str) -> Option<Self> {
        match s {
            "efficient" => Some(Self::Efficient),
            "smooth" => Some(Self::Smooth),
            _ => None,
        }
    }

    /// Shortest time between two shown images of a scrolling graph; `None` = no cap.
    pub fn step_interval(self) -> Option<std::time::Duration> {
        match self {
            Self::Efficient => Some(std::time::Duration::from_secs(1) / Self::EFFICIENT_PER_SEC),
            Self::Smooth => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortDirection {
    Ascending,
    #[default]
    Descending,
}

impl SortDirection {
    pub fn token(self) -> &'static str {
        match self {
            Self::Ascending => "ascending",
            Self::Descending => "descending",
        }
    }

    fn from_token(s: &str) -> Option<Self> {
        match s {
            "ascending" => Some(Self::Ascending),
            "descending" => Some(Self::Descending),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub update_speed: UpdateSpeed,
    pub visual_frame_rate: u32,
    pub graph_pixels_per_update: u32,
    pub compressed_graph_time: bool,
    pub graph_history_multiplier: u32,
    pub smooth_graph_curves: bool,
    /// key `graphScrollMode`
    pub graph_scroll: GraphScroll,
    pub visual_bloom_level: u32,
    pub color_keyed_graphs: bool,
    pub highlight_process_updates: bool,
    pub show_self_in_reports: bool,
    pub per_core_cpu_statistics: bool,
    pub default_page: String,
    pub temperature_unit: TemperatureUnit,
    pub network_throughput_unit: ThroughputUnit,
    pub uptime_visible: bool,
    pub process_table_sort_column: String,
    pub process_table_sort_direction: SortDirection,
    pub process_table_hidden_columns: Vec<String>,
    /// theme id: a built-in or a file in the user's themes directory (crate::themes)
    pub theme: String,
    pub display_mode: String,
    pub combined_disks: bool,
    pub combined_network: bool,
    /// device open on Performance: kind token and persistent id.
    pub performance_selected_device_kind: String,
    pub performance_selected_device_id: String,
    /// Processes as a tree (key `processTreeEnabled`)
    pub process_tree_enabled: bool,
    pub sidebar_visible: bool,
    pub status_bar_visible: bool,
    /// cells; `None` = layout default
    pub sidebar_width: Option<u16>,
    /// GUI window background opacity in percent (key `windowOpacity`, saved as 0.3..1.0)
    pub window_opacity: u32,
    /// GUI blur of what shows through the window, 0 (none) to [`MAX_WINDOW_BLUR`] (key `windowBlur`)
    pub window_blur: u32,
    /// where the GUI window was, per monitor configuration (key `windowPlacements`)
    pub window_placements: BTreeMap<String, WindowPlacement>,
    /// unknown keys, carried through on save
    pub extra: Map<String, Json>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            update_speed: UpdateSpeed::Medium,
            visual_frame_rate: 60,
            graph_pixels_per_update: 16,
            compressed_graph_time: true,
            graph_history_multiplier: 15,
            smooth_graph_curves: true,
            graph_scroll: GraphScroll::Efficient,
            visual_bloom_level: 7,
            color_keyed_graphs: false,
            highlight_process_updates: true,
            show_self_in_reports: false,
            per_core_cpu_statistics: false,
            default_page: "summary".into(),
            temperature_unit: TemperatureUnit::Celsius,
            network_throughput_unit: ThroughputUnit::Bytes,
            uptime_visible: true,
            process_table_sort_column: "memory".into(),
            process_table_sort_direction: SortDirection::Descending,
            process_table_hidden_columns: Vec::new(),
            theme: crate::themes::DEFAULT.into(),
            display_mode: "color".into(),
            combined_disks: true,
            combined_network: true,
            performance_selected_device_kind: "cpu".into(),
            performance_selected_device_id: String::new(),
            process_tree_enabled: true,
            sidebar_visible: true,
            status_bar_visible: true,
            sidebar_width: None,
            window_opacity: 85,
            window_blur: 0,
            window_placements: BTreeMap::new(),
            extra: Map::new(),
        }
    }
}

/// The GUI window's outer position in the window system's units (points on macOS, device px elsewhere;
/// `None` where it hides positions, as Wayland does), its inner size in logical px (so a display scale
/// never compounds), and whether it was maximised.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowPlacement {
    pub position: Option<(i32, i32)>,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

impl WindowPlacement {
    fn to_json(self) -> Json {
        let mut o = serde_json::json!({
            "width": self.width,
            "height": self.height,
            "maximized": self.maximized,
        });
        if let Some((x, y)) = self.position {
            o["x"] = x.into();
            o["y"] = y.into();
        }
        o
    }

    fn from_json(v: &Json) -> Option<Self> {
        let int = |k: &str| v.get(k)?.as_i64().and_then(|n| i32::try_from(n).ok());
        let size = |k: &str| {
            v.get(k)?
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n > 0)
        };
        Some(Self {
            position: int("x").zip(int("y")),
            width: size("width")?,
            height: size("height")?,
            maximized: v.get("maximized").and_then(Json::as_bool).unwrap_or(false),
        })
    }
}

/// Result of a load: the settings plus every problem noticed (shown in diagnostics, never fatal).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Loaded {
    pub settings: Settings,
    pub errors: Vec<String>,
}

const KNOWN_KEYS: [&str; 36] = [
    "schemaVersion",
    "windowOpacity",
    "windowBlur",
    "updateSpeed",
    "visualFrameRate",
    "highFrequencyVisuals",
    "graphPixelsPerUpdate",
    "compressedGraphTime",
    "graphHistoryMultiplier",
    "smoothGraphCurves",
    "graphScrollMode",
    "visualBloomLevel",
    "visualBloom",
    "colorKeyedGraphs",
    // retired: no dashed graph lines; known, so an old file's value is dropped on save
    "dashedSummaryGraphLines",
    "highlightProcessUpdates",
    "showSelfInReports",
    "perCoreCpuStatistics",
    "defaultPage",
    "temperatureUnit",
    "networkThroughputUnit",
    "uptimeVisible",
    "processTableSortColumn",
    "processTableSortDirection",
    "processTableHiddenColumns",
    "theme",
    "displayMode",
    "combinedDisks",
    "combinedNetwork",
    "performanceSelectedDeviceKind",
    "performanceSelectedDeviceId",
    "processTreeEnabled",
    "sidebarVisible",
    "statusBarVisible",
    "sidebarWidth",
    "windowPlacements",
];

/// `dirs::config_dir()/loadout/settings.json`.
pub fn default_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("loadout").join("settings.json"))
}

fn suffix() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    format!("{secs}-{}", std::process::id())
}

fn with_suffix(path: &Path, infix: &str) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!("{name}.{infix}.{}", suffix()))
}

struct Reader<'a> {
    obj: &'a Map<String, Json>,
    errors: &'a mut Vec<String>,
}

impl Reader<'_> {
    fn get(&self, key: &str) -> Option<&Json> {
        self.obj.get(key)
    }

    fn type_error(&mut self, key: &str, what: &str) {
        self.errors.push(format!("{key} must be {what}"));
    }

    fn bool(&mut self, key: &str, slot: &mut bool) {
        match self.get(key) {
            None => {}
            Some(Json::Bool(b)) => *slot = *b,
            Some(_) => self.type_error(key, "boolean"),
        }
    }

    fn uint(&mut self, key: &str, range: std::ops::RangeInclusive<u64>, slot: &mut u32) {
        match self.get(key) {
            None => {}
            Some(v) => match v.as_u64() {
                Some(n) if range.contains(&n) => *slot = n as u32,
                Some(_) => {}
                None => self.type_error(key, "an unsigned integer"),
            },
        }
    }

    fn string(&mut self, key: &str) -> Option<String> {
        match self.get(key) {
            None => None,
            Some(Json::String(s)) => Some(s.clone()),
            Some(_) => {
                self.type_error(key, "a string");
                None
            }
        }
    }

    fn token<T>(&mut self, key: &str, parse: impl Fn(&str) -> Option<T>, slot: &mut T) {
        if let Some(v) = self.string(key).and_then(|s| parse(&s)) {
            *slot = v;
        }
    }

    fn one_of(&mut self, key: &str, allowed: &[&str], slot: &mut String) {
        self.token(key, |s| allowed.contains(&s).then(|| s.to_string()), slot);
    }

    fn strings(&mut self, key: &str, slot: &mut Vec<String>) {
        match self.get(key) {
            None => {}
            Some(Json::Array(a)) if a.iter().all(Json::is_string) => {
                *slot = a.iter().filter_map(|v| v.as_str().map(String::from)).collect();
            }
            Some(_) => self.type_error(key, "an array of strings"),
        }
    }
}

impl Settings {
    /// Applies the per-key rules of
    fn from_object(obj: &Map<String, Json>, errors: &mut Vec<String>) -> Self {
        let mut s = Settings::default();
        let mut r = Reader { obj, errors };
        // a bad or missing value loads as the default
        // loadout never starts paused (a launch with no data looks broken).
        // Older versions saved "paused" on `p`: it loads as the
        // default, medium; pausing is a session state now (App::paused) and is never saved
        r.token(
            "updateSpeed",
            |k| UpdateSpeed::from_key(k).filter(|s| *s != UpdateSpeed::Paused),
            &mut s.update_speed,
        );
        if r.get("visualFrameRate").is_some() {
            let mut fps = s.visual_frame_rate;
            r.uint("visualFrameRate", 0..=u64::from(u32::MAX), &mut fps);
            if FRAME_RATES.contains(&fps) {
                s.visual_frame_rate = fps;
            }
        } else {
            let mut hf = true;
            r.bool("highFrequencyVisuals", &mut hf);
            s.visual_frame_rate = if hf { 60 } else { 0 };
        }
        r.uint("graphPixelsPerUpdate", 1..=32, &mut s.graph_pixels_per_update);
        r.bool("compressedGraphTime", &mut s.compressed_graph_time);
        r.uint("graphHistoryMultiplier", 4..=63, &mut s.graph_history_multiplier);
        r.bool("smoothGraphCurves", &mut s.smooth_graph_curves);
        r.token("graphScrollMode", GraphScroll::from_token, &mut s.graph_scroll);
        if r.get("visualBloomLevel").is_some() {
            r.uint("visualBloomLevel", 1..=11, &mut s.visual_bloom_level);
        } else if r.get("visualBloom").is_some() {
            let mut on = true;
            r.bool("visualBloom", &mut on);
            s.visual_bloom_level = if on { 11 } else { 1 };
        }
        // the GUI's translucent background, as kitty's background_opacity; the default
        // is the reference kitty config's (testing/kitty/reference)
        match r.get("windowOpacity").map(Json::as_f64) {
            None => {}
            Some(Some(v)) if (f64::from(MIN_WINDOW_OPACITY) / 100.0..=1.0).contains(&v) => {
                s.window_opacity = (v * 100.0).round() as u32
            }
            Some(Some(_)) => {}
            Some(None) => r.type_error("windowOpacity", "a number"),
        }
        r.uint("windowBlur", 0..=u64::from(MAX_WINDOW_BLUR), &mut s.window_blur);
        r.bool("colorKeyedGraphs", &mut s.color_keyed_graphs);
        r.bool("highlightProcessUpdates", &mut s.highlight_process_updates);
        r.bool("showSelfInReports", &mut s.show_self_in_reports);
        r.bool("perCoreCpuStatistics", &mut s.per_core_cpu_statistics);
        r.one_of("defaultPage", &DEFAULT_PAGES, &mut s.default_page);
        r.token("temperatureUnit", TemperatureUnit::from_token, &mut s.temperature_unit);
        r.token(
            "networkThroughputUnit",
            ThroughputUnit::from_token,
            &mut s.network_throughput_unit,
        );
        r.bool("uptimeVisible", &mut s.uptime_visible);
        // a column the host lacks resets the pair
        let column = r.string("processTableSortColumn");
        let mut direction = s.process_table_sort_direction;
        r.token("processTableSortDirection", SortDirection::from_token, &mut direction);
        match column {
            Some(c) if !SORT_COLUMNS.contains(&c.as_str()) => {}
            Some(c) => {
                s.process_table_sort_column = c;
                s.process_table_sort_direction = direction;
            }
            None => s.process_table_sort_direction = direction,
        }
        r.strings("processTableHiddenColumns", &mut s.process_table_hidden_columns);
        // any non-empty id is kept: a theme file may come back; a missing one shows the default
        r.token("theme", |t| (!t.is_empty()).then(|| t.to_lowercase()), &mut s.theme);
        r.one_of("displayMode", &DISPLAY_MODES, &mut s.display_mode);
        r.bool("combinedDisks", &mut s.combined_disks);
        r.bool("combinedNetwork", &mut s.combined_network);
        // any non-empty kind token is kept; the page falls back when the kind is gone
        if let Some(k) = r.string("performanceSelectedDeviceKind").filter(|k| !k.is_empty()) {
            s.performance_selected_device_kind = k;
        }
        if let Some(id) = r.string("performanceSelectedDeviceId") {
            s.performance_selected_device_id = id;
        }
        r.bool("processTreeEnabled", &mut s.process_tree_enabled);
        r.bool("sidebarVisible", &mut s.sidebar_visible);
        r.bool("statusBarVisible", &mut s.status_bar_visible);
        match r.get("sidebarWidth") {
            None => {}
            Some(v) => match v.as_f64() {
                Some(w) if w.is_finite() && (1.0..=200.0).contains(&w) => s.sidebar_width = Some(w as u16),
                Some(_) => {}
                None => r.type_error("sidebarWidth", "a number"),
            },
        }
        match r.get("windowPlacements") {
            None => {}
            Some(Json::Object(m)) => {
                // a malformed entry is dropped alone: the window opens where the system puts it
                s.window_placements = m
                    .iter()
                    .filter_map(|(k, v)| Some((k.clone(), WindowPlacement::from_json(v)?)))
                    .collect();
            }
            Some(_) => r.type_error("windowPlacements", "an object"),
        }
        s.extra = obj
            .iter()
            .filter(|(k, _)| !KNOWN_KEYS.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        s
    }

    /// Parses file contents (already size-checked). `Err` means the JSON did not parse.
    pub fn from_json_text(text: &[u8]) -> Result<Loaded, serde_json::Error> {
        let root: Json = serde_json::from_slice(text)?;
        let mut errors = Vec::new();
        let Json::Object(obj) = root else {
            errors.push("settings root must be an object".into());
            return Ok(Loaded {
                settings: Settings::default(),
                errors,
            });
        };
        match obj.get("schemaVersion").and_then(Json::as_u64) {
            Some(SCHEMA_VERSION) => {}
            Some(1..=SCHEMA_VERSION) => {
                errors.push("settings definition changed; all settings reset to defaults".into());
                return Ok(Loaded {
                    settings: Settings::default(),
                    errors,
                });
            }
            _ => {
                errors.push("unsupported or missing settings schema version".into());
                return Ok(Loaded {
                    settings: Settings::default(),
                    errors,
                });
            }
        }
        let settings = Settings::from_object(&obj, &mut errors);
        Ok(Loaded { settings, errors })
    }

    /// Loads
    pub fn load(path: &Path) -> Loaded {
        let mut errors = Vec::new();
        let defaults = |errors: Vec<String>| Loaded {
            settings: Settings::default(),
            errors,
        };
        let mut file = match File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return defaults(errors),
            Err(_) => {
                errors.push("could not open settings file".into());
                return defaults(errors);
            }
        };
        let mut buf = Vec::new();
        if Read::by_ref(&mut file)
            .take(SIZE_LIMIT + 1)
            .read_to_end(&mut buf)
            .is_err()
        {
            errors.push("could not read settings file".into());
            return defaults(errors);
        }
        if buf.len() as u64 > SIZE_LIMIT {
            errors.push("settings file exceeds size limit".into());
            return defaults(errors);
        }
        drop(file);
        match Settings::from_json_text(&buf) {
            Ok(loaded) => loaded,
            Err(_) => {
                if let Err(e) = fs::rename(path, with_suffix(path, "corrupt")) {
                    errors.push(format!("quarantine failed: {e}"));
                }
                errors.push("settings file is not valid JSON".into());
                defaults(errors)
            }
        }
    }

    pub fn to_json(&self) -> Json {
        let mut o = self.extra.clone();
        let mut put = |k: &str, v: Json| {
            o.insert(k.to_string(), v);
        };
        put("schemaVersion", SCHEMA_VERSION.into());
        put("updateSpeed", self.update_speed.key().into());
        put("visualFrameRate", self.visual_frame_rate.into());
        put("highFrequencyVisuals", (self.visual_frame_rate != 0).into());
        put("graphPixelsPerUpdate", self.graph_pixels_per_update.into());
        put("compressedGraphTime", self.compressed_graph_time.into());
        put("graphHistoryMultiplier", self.graph_history_multiplier.into());
        put("smoothGraphCurves", self.smooth_graph_curves.into());
        put("graphScrollMode", self.graph_scroll.token().into());
        put("windowOpacity", (f64::from(self.window_opacity) / 100.0).into());
        put("windowBlur", self.window_blur.into());
        put("visualBloomLevel", self.visual_bloom_level.into());
        put("visualBloom", (self.visual_bloom_level > 1).into());
        put("colorKeyedGraphs", self.color_keyed_graphs.into());
        put("highlightProcessUpdates", self.highlight_process_updates.into());
        put("showSelfInReports", self.show_self_in_reports.into());
        put("perCoreCpuStatistics", self.per_core_cpu_statistics.into());
        put("defaultPage", self.default_page.clone().into());
        put("temperatureUnit", self.temperature_unit.token().into());
        put("networkThroughputUnit", self.network_throughput_unit.token().into());
        put("uptimeVisible", self.uptime_visible.into());
        put("processTableSortColumn", self.process_table_sort_column.clone().into());
        put(
            "processTableSortDirection",
            self.process_table_sort_direction.token().into(),
        );
        put(
            "processTableHiddenColumns",
            self.process_table_hidden_columns.clone().into(),
        );
        put("theme", self.theme.clone().into());
        put("displayMode", self.display_mode.clone().into());
        put("combinedDisks", self.combined_disks.into());
        put("combinedNetwork", self.combined_network.into());
        put(
            "performanceSelectedDeviceKind",
            self.performance_selected_device_kind.clone().into(),
        );
        put(
            "performanceSelectedDeviceId",
            self.performance_selected_device_id.clone().into(),
        );
        put("processTreeEnabled", self.process_tree_enabled.into());
        put("sidebarVisible", self.sidebar_visible.into());
        put("statusBarVisible", self.status_bar_visible.into());
        if let Some(w) = self.sidebar_width {
            put("sidebarWidth", w.into());
        }
        if !self.window_placements.is_empty() {
            let m = self.window_placements.iter().map(|(k, p)| (k.clone(), p.to_json()));
            put("windowPlacements", Json::Object(m.collect()));
        }
        Json::Object(o)
    }

    /// Atomic save: temp file beside the target, fsync, rename.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = with_suffix(path, "tmp");
        let mut text = serde_json::to_vec_pretty(&self.to_json()).map_err(io::Error::other)?;
        text.push(b'\n');
        let result = (|| {
            let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
            f.write_all(&text)?;
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    /// `--transparency` (percent) and `--blur`, clamped to what the settings allow; whether any was given.
    pub fn apply_window_overrides(&mut self, transparency: Option<u32>, blur: Option<u32>) -> bool {
        if let Some(t) = transparency {
            self.window_opacity = 100 - t.min(100 - MIN_WINDOW_OPACITY);
        }
        if let Some(b) = blur {
            self.window_blur = b.min(MAX_WINDOW_BLUR);
        }
        transparency.is_some() || blur.is_some()
    }

    /// `--theme`: sets theme `id` when there is one by that name; returns whether it did, or why not.
    pub fn apply_theme(&mut self, id: Option<&str>) -> Result<bool, String> {
        let Some(id) = id else { return Ok(false) };
        let reg = crate::themes::registry();
        if !reg.ids().contains(&id) {
            return Err(format!("no theme {id:?}; there are: {}", reg.ids().join(", ")));
        }
        self.theme = id.into();
        Ok(true)
    }

    pub fn tint(&self) -> loadout_render::DisplayTint {
        loadout_render::DisplayTint::from_token(&self.display_mode)
    }
}

/// One row of the Settings page. Order follows
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Theme,
    DisplayMode,
    WindowTransparency,
    WindowBlur,
    VisualBloomLevel,
    TemperatureUnit,
    NetworkThroughputUnit,
    ColorKeyedGraphs,
    SmoothGraphCurves,
    CompressedGraphTime,
    GraphHistoryMultiplier,
    GraphPixelsPerUpdate,
    VisualFrameRate,
    GraphScroll,
    HighlightProcessUpdates,
    UpdateSpeed,
    DefaultPage,
    ShowSelfInReports,
    PerCoreCpuStatistics,
    UptimeVisible,
    CombinedDisks,
    CombinedNetwork,
    SidebarVisible,
    StatusBarVisible,
}

pub const GROUPS: [(&str, &[Item]); 4] = [
    (
        "Appearance",
        &[
            Item::Theme,
            Item::DisplayMode,
            Item::VisualBloomLevel,
            Item::TemperatureUnit,
            Item::NetworkThroughputUnit,
            Item::WindowTransparency,
            Item::WindowBlur,
        ],
    ),
    (
        "Graphs",
        &[
            Item::ColorKeyedGraphs,
            Item::SmoothGraphCurves,
            Item::CompressedGraphTime,
            Item::GraphHistoryMultiplier,
            Item::GraphPixelsPerUpdate,
            Item::VisualFrameRate,
            Item::GraphScroll,
            Item::HighlightProcessUpdates,
        ],
    ),
    (
        "Data",
        &[
            Item::UpdateSpeed,
            Item::DefaultPage,
            Item::ShowSelfInReports,
            Item::PerCoreCpuStatistics,
        ],
    ),
    (
        "View",
        &[
            Item::UptimeVisible,
            Item::CombinedDisks,
            Item::CombinedNetwork,
            Item::SidebarVisible,
            Item::StatusBarVisible,
        ],
    ),
];

/// Start pages offered on the Settings page: the subset of `defaultPage` values this build has.
pub const OFFERED_PAGES: [&str; 3] = ["summary", "performance", "processes"];

fn step_in<T: PartialEq + Copy>(all: &[T], cur: T, delta: i32) -> T {
    let n = all.len() as i32;
    let i = all.iter().position(|v| *v == cur).unwrap_or(0) as i32;
    all[(i + delta).rem_euclid(n) as usize]
}

/// The theme `delta` steps from `cur` among those there are; from an unknown one, the first that way.
pub fn step_theme(cur: &str, delta: i32) -> String {
    let ids = crate::themes::registry().ids();
    let n = ids.len() as i32;
    let i = match ids.iter().position(|t| *t == cur) {
        Some(i) => i as i32 + delta,
        None if delta > 0 => 0,
        None => n - 1,
    };
    ids[i.rem_euclid(n) as usize].to_string()
}

fn step_clamped(cur: u32, delta: i32, min: u32, max: u32) -> u32 {
    (cur as i64 + delta as i64).clamp(min as i64, max as i64) as u32
}

/// What the status bar shows at start: the first problem with the settings, else with the themes.
pub fn first_notice(loaded: &Loaded) -> Option<String> {
    loaded
        .errors
        .first()
        .or_else(|| crate::themes::registry().errors.first())
        .cloned()
}

/// Applies `--theme` to `loaded`; an unknown name becomes the first notice. Returns whether it set one.
pub fn apply_theme_arg(loaded: &mut Loaded, id: Option<&str>) -> bool {
    match loaded.settings.apply_theme(id) {
        Ok(set) => set,
        Err(e) => {
            loaded.errors.insert(0, e);
            false
        }
    }
}

/// One step of `step` (`delta` ±1); a value off the grid goes to the next grid value that way.
fn step_on_grid(cur: u32, delta: i32, step: u32, min: u32, max: u32) -> u32 {
    let off = cur % step;
    let next = match (off, delta > 0) {
        (0, _) => cur as i64 + i64::from(delta) * i64::from(step),
        (_, true) => i64::from(cur - off + step),
        (_, false) => i64::from(cur - off),
    };
    next.clamp(min as i64, max as i64) as u32
}

fn on_off(b: bool) -> String {
    if b { "On".into() } else { "Off".into() }
}

fn title_case(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

impl Item {
    pub fn all() -> impl Iterator<Item = Item> {
        GROUPS.iter().flat_map(|(_, items)| items.iter().copied())
    }

    pub fn label(self) -> &'static str {
        match self {
            Item::Theme => "Theme",
            Item::DisplayMode => "Display colour",
            Item::VisualBloomLevel => "Colour strength (bloom)",
            Item::TemperatureUnit => "Temperature unit",
            Item::NetworkThroughputUnit => "Network throughput unit",
            Item::ColorKeyedGraphs => "Color keyed graphs",
            Item::SmoothGraphCurves => "Smooth graph curves",
            Item::CompressedGraphTime => "Compress older history",
            Item::GraphHistoryMultiplier => "History multiplier",
            Item::GraphPixelsPerUpdate => "Pixels per update",
            Item::VisualFrameRate => "Visual frame rate",
            Item::GraphScroll => "Graph scrolling",
            Item::WindowTransparency => "Window transparency (GUI)",
            Item::WindowBlur => "Window blur (GUI)",
            Item::HighlightProcessUpdates => "Highlight process updates",
            Item::UpdateSpeed => "Real-time update speed",
            Item::DefaultPage => "Default start page",
            Item::ShowSelfInReports => "Show loadout in reports",
            Item::PerCoreCpuStatistics => "Per core CPU statistics",
            Item::UptimeVisible => "Show uptime",
            Item::CombinedDisks => "Combined disks",
            Item::CombinedNetwork => "Combined network",
            Item::SidebarVisible => "Show sidebar",
            Item::StatusBarVisible => "Show status bar",
        }
    }

    pub fn value(self, s: &Settings) -> String {
        match self {
            Item::Theme => crate::themes::registry().get(&s.theme).name.clone(),
            Item::DisplayMode => title_case(&s.display_mode),
            Item::VisualBloomLevel => format!("{} of 11", s.visual_bloom_level),
            Item::WindowTransparency => format!("{} %", 100 - s.window_opacity),
            Item::WindowBlur => match s.window_blur {
                0 => "Off".into(),
                n => format!("{n} of {MAX_WINDOW_BLUR}"),
            },
            Item::TemperatureUnit => match s.temperature_unit {
                TemperatureUnit::Celsius => "°C".into(),
                TemperatureUnit::Fahrenheit => "°F".into(),
            },
            Item::NetworkThroughputUnit => match s.network_throughput_unit {
                ThroughputUnit::Bytes => "Bytes/s".into(),
                ThroughputUnit::Bits => "Bits/s".into(),
            },
            Item::ColorKeyedGraphs => on_off(s.color_keyed_graphs),
            Item::SmoothGraphCurves => on_off(s.smooth_graph_curves),
            Item::CompressedGraphTime => on_off(s.compressed_graph_time),
            Item::GraphHistoryMultiplier => format!("{}×", s.graph_history_multiplier),
            Item::GraphPixelsPerUpdate => format!("{} px", s.graph_pixels_per_update),
            Item::VisualFrameRate => match s.visual_frame_rate {
                0 => "Off".into(),
                n => loadout_render::format::frame_rate(n),
            },
            Item::GraphScroll => match s.graph_scroll {
                GraphScroll::Efficient => format!("Efficient — {}/sec", GraphScroll::EFFICIENT_PER_SEC),
                GraphScroll::Smooth => "Smooth".into(),
            },
            Item::HighlightProcessUpdates => on_off(s.highlight_process_updates),
            Item::UpdateSpeed => speed_label(s.update_speed),
            Item::DefaultPage => title_case(&s.default_page),
            Item::ShowSelfInReports => on_off(s.show_self_in_reports),
            Item::PerCoreCpuStatistics => on_off(s.per_core_cpu_statistics),
            Item::UptimeVisible => on_off(s.uptime_visible),
            Item::CombinedDisks => on_off(s.combined_disks),
            Item::CombinedNetwork => on_off(s.combined_network),
            Item::SidebarVisible => on_off(s.sidebar_visible),
            Item::StatusBarVisible => on_off(s.status_bar_visible),
        }
    }

    /// Changes the value by one step (`delta` ±1); booleans toggle.
    pub fn adjust(self, s: &mut Settings, delta: i32) {
        let flip = |b: &mut bool| *b = !*b;
        match self {
            Item::Theme => s.theme = step_theme(&s.theme, delta),
            Item::DisplayMode => {
                let cur = DISPLAY_MODES.iter().position(|m| *m == s.display_mode).unwrap_or(0);
                s.display_mode = step_in(&DISPLAY_MODES, DISPLAY_MODES[cur], delta).into();
            }
            Item::VisualBloomLevel => s.visual_bloom_level = step_clamped(s.visual_bloom_level, delta, 1, 11),
            Item::WindowTransparency => {
                s.window_opacity = 100 - step_on_grid(100 - s.window_opacity, delta, 5, 0, 100 - MIN_WINDOW_OPACITY)
            }
            Item::WindowBlur => s.window_blur = step_clamped(s.window_blur, delta, 0, MAX_WINDOW_BLUR),
            Item::TemperatureUnit => {
                s.temperature_unit = step_in(
                    &[TemperatureUnit::Celsius, TemperatureUnit::Fahrenheit],
                    s.temperature_unit,
                    delta,
                )
            }
            Item::NetworkThroughputUnit => {
                s.network_throughput_unit = step_in(
                    &[ThroughputUnit::Bytes, ThroughputUnit::Bits],
                    s.network_throughput_unit,
                    delta,
                )
            }
            Item::ColorKeyedGraphs => flip(&mut s.color_keyed_graphs),
            Item::SmoothGraphCurves => flip(&mut s.smooth_graph_curves),
            Item::CompressedGraphTime => flip(&mut s.compressed_graph_time),
            Item::GraphHistoryMultiplier => {
                s.graph_history_multiplier = step_clamped(s.graph_history_multiplier, delta, 4, 63)
            }
            Item::GraphPixelsPerUpdate => {
                s.graph_pixels_per_update = step_clamped(s.graph_pixels_per_update, delta, 1, 32)
            }
            Item::VisualFrameRate => s.visual_frame_rate = step_in(&FRAME_RATES, s.visual_frame_rate, delta),
            Item::GraphScroll => {
                s.graph_scroll = step_in(&[GraphScroll::Efficient, GraphScroll::Smooth], s.graph_scroll, delta)
            }
            Item::HighlightProcessUpdates => flip(&mut s.highlight_process_updates),
            // only sampling speeds: a saved "paused" would start the next launch paused (`p` pauses)
            Item::UpdateSpeed => s.update_speed = step_in(&SPEEDS, s.update_speed, delta),
            Item::DefaultPage => {
                let cur = OFFERED_PAGES.iter().position(|p| *p == s.default_page).unwrap_or(0);
                s.default_page = step_in(&OFFERED_PAGES, OFFERED_PAGES[cur], delta).into();
            }
            Item::ShowSelfInReports => flip(&mut s.show_self_in_reports),
            Item::PerCoreCpuStatistics => flip(&mut s.per_core_cpu_statistics),
            Item::UptimeVisible => flip(&mut s.uptime_visible),
            Item::CombinedDisks => flip(&mut s.combined_disks),
            Item::CombinedNetwork => flip(&mut s.combined_network),
            Item::SidebarVisible => flip(&mut s.sidebar_visible),
            Item::StatusBarVisible => flip(&mut s.status_bar_visible),
        }
    }
}

/// "Fast — 4/sec" style label.
pub fn speed_label(speed: UpdateSpeed) -> String {
    match speed.interval() {
        Some(i) => format!(
            "{} — {}",
            speed.label(),
            loadout_render::format::update_rate(i.as_millis() as u64)
        ),
        None => speed.label().into(),
    }
}

/// The speeds a setting can hold, fastest first: every one but paused.
pub const SPEEDS: [UpdateSpeed; 4] = [
    UpdateSpeed::High,
    UpdateSpeed::Medium,
    UpdateSpeed::Normal,
    UpdateSpeed::Slow,
];

/// One step along high … slow; never to paused (a speed outside [`SPEEDS`] steps to `slow`, defensively).
pub fn step_speed(cur: UpdateSpeed, faster: bool) -> UpdateSpeed {
    match SPEEDS.iter().position(|s| *s == cur) {
        None => UpdateSpeed::Slow,
        Some(i) if faster => SPEEDS[i.saturating_sub(1)],
        Some(i) => SPEEDS[(i + 1).min(SPEEDS.len() - 1)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "loadout-settings-{name}-{}-{}",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos())
            ));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }

        fn file(&self) -> PathBuf {
            self.0.join("settings.json")
        }

        fn entries(&self) -> Vec<String> {
            let mut v: Vec<String> = fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn load_text(text: &str) -> Loaded {
        Settings::from_json_text(text.as_bytes()).unwrap()
    }

    #[test]
    fn missing_file_is_first_run() {
        let d = TempDir::new("missing");
        let l = Settings::load(&d.file());
        assert_eq!(l.settings, Settings::default());
        assert!(l.errors.is_empty());
    }

    #[test]
    fn defaults_match_spec() {
        let s = Settings::default();
        assert_eq!(s.update_speed, UpdateSpeed::Medium);
        assert_eq!(s.visual_frame_rate, 60);
        assert_eq!(s.graph_pixels_per_update, 16);
        assert!(s.compressed_graph_time);
        assert_eq!(s.graph_history_multiplier, 15);
        assert_eq!(s.visual_bloom_level, 7);
        assert!(s.smooth_graph_curves && s.highlight_process_updates && s.uptime_visible);
        assert!(!s.color_keyed_graphs && !s.show_self_in_reports && !s.per_core_cpu_statistics);
        assert_eq!(s.default_page, "summary");
        assert_eq!(s.process_table_sort_column, "memory");
        assert_eq!(s.process_table_sort_direction, SortDirection::Descending);
        assert_eq!(s.display_mode, "color");
        assert!(s.combined_disks && s.combined_network);
        assert_eq!(s.graph_scroll, GraphScroll::Efficient);
    }

    #[test]
    fn graph_scroll_mode_key() {
        assert_eq!(
            load_text(r#"{"schemaVersion":12,"graphScrollMode":"smooth"}"#)
                .settings
                .graph_scroll,
            GraphScroll::Smooth
        );
        // unknown token: the default; a non-string is a type error
        assert_eq!(
            load_text(r#"{"schemaVersion":12,"graphScrollMode":"fast"}"#)
                .settings
                .graph_scroll,
            GraphScroll::Efficient
        );
        let l = load_text(r#"{"schemaVersion":12,"graphScrollMode":1}"#);
        assert_eq!(l.errors, vec!["graphScrollMode must be a string"]);
        assert!(!l.settings.extra.contains_key("graphScrollMode"), "a known key");
        assert_eq!(
            GraphScroll::Efficient.step_interval(),
            Some(std::time::Duration::from_millis(50))
        );
        assert_eq!(GraphScroll::Smooth.step_interval(), None);
    }

    #[test]
    fn oversize_file_uses_defaults() {
        let d = TempDir::new("big");
        let mut text = String::from("{\"schemaVersion\":12,\"pad\":\"");
        text.push_str(&"x".repeat(SIZE_LIMIT as usize));
        text.push_str("\"}");
        fs::write(d.file(), text).unwrap();
        let l = Settings::load(&d.file());
        assert_eq!(l.settings, Settings::default());
        assert_eq!(l.errors, vec!["settings file exceeds size limit".to_string()]);
        assert!(d.file().exists());
    }

    #[test]
    fn corrupt_file_is_quarantined() {
        let d = TempDir::new("corrupt");
        fs::write(d.file(), "{ not json").unwrap();
        let l = Settings::load(&d.file());
        assert_eq!(l.settings, Settings::default());
        assert!(!d.file().exists());
        let entries = d.entries();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].starts_with("settings.json.corrupt."));
    }

    #[test]
    fn root_must_be_object() {
        let l = load_text("[1,2]");
        assert_eq!(l.settings, Settings::default());
        assert_eq!(l.errors, vec!["settings root must be an object".to_string()]);
    }

    #[test]
    fn schema_version_rules() {
        for text in [
            r#"{"updateSpeed":"slow"}"#,
            r#"{"schemaVersion":0,"updateSpeed":"slow"}"#,
            r#"{"schemaVersion":13,"updateSpeed":"slow"}"#,
            r#"{"schemaVersion":"12","updateSpeed":"slow"}"#,
            r#"{"schemaVersion":-1,"updateSpeed":"slow"}"#,
        ] {
            let l = load_text(text);
            assert_eq!(l.settings.update_speed, UpdateSpeed::Medium, "{text}");
            assert_eq!(
                l.errors,
                vec!["unsupported or missing settings schema version".to_string()]
            );
        }
        let l = load_text(r#"{"schemaVersion":11,"updateSpeed":"slow"}"#);
        assert_eq!(l.settings, Settings::default());
        assert_eq!(
            l.errors,
            vec!["settings definition changed; all settings reset to defaults".to_string()]
        );
    }

    #[test]
    fn per_key_types_and_ranges() {
        let l = load_text(
            r#"{"schemaVersion":12,
                "updateSpeed":3,
                "visualFrameRate":45,
                "graphPixelsPerUpdate":33,
                "graphHistoryMultiplier":"x",
                "smoothGraphCurves":"yes",
                "visualBloomLevel":0,
                "colorKeyedGraphs":true,
                "defaultPage":"nowhere",
                "temperatureUnit":"Kelvin",
                "networkThroughputUnit":"bitsPerSecond",
                "processTableHiddenColumns":["pid",3],
                "displayMode":"GREEN",
                "combinedDisks":false}"#,
        );
        let s = &l.settings;
        assert_eq!(s.update_speed, UpdateSpeed::Medium);
        assert_eq!(s.visual_frame_rate, 60);
        assert_eq!(s.graph_pixels_per_update, 16);
        assert_eq!(s.graph_history_multiplier, 15);
        assert!(s.smooth_graph_curves);
        assert_eq!(s.visual_bloom_level, 7);
        assert!(s.color_keyed_graphs);
        assert_eq!(s.default_page, "summary");
        assert_eq!(s.temperature_unit, TemperatureUnit::Celsius);
        assert_eq!(s.network_throughput_unit, ThroughputUnit::Bits);
        assert!(s.process_table_hidden_columns.is_empty());
        assert_eq!(s.display_mode, "color");
        assert!(!s.combined_disks);
        assert_eq!(
            l.errors,
            vec![
                "updateSpeed must be a string",
                "graphHistoryMultiplier must be an unsigned integer",
                "smoothGraphCurves must be boolean",
                "processTableHiddenColumns must be an array of strings",
            ]
        );
    }

    #[test]
    fn valid_values_are_read() {
        let l = load_text(
            r#"{"schemaVersion":12,"updateSpeed":"high","visualFrameRate":15,"graphPixelsPerUpdate":1,
                "graphHistoryMultiplier":63,"visualBloomLevel":11,"defaultPage":"processes",
                "temperatureUnit":"fahrenheit","processTableSortColumn":"cpu",
                "processTableSortDirection":"ascending","processTableHiddenColumns":["user"],
                "displayMode":"amber","uptimeVisible":false}"#,
        );
        let s = &l.settings;
        assert!(l.errors.is_empty());
        assert_eq!(s.update_speed, UpdateSpeed::High);
        assert_eq!(s.visual_frame_rate, 15);
        assert_eq!(s.graph_pixels_per_update, 1);
        assert_eq!(s.graph_history_multiplier, 63);
        assert_eq!(s.visual_bloom_level, 11);
        assert_eq!(s.default_page, "processes");
        assert_eq!(s.temperature_unit, TemperatureUnit::Fahrenheit);
        assert_eq!(s.process_table_sort_column, "cpu");
        assert_eq!(s.process_table_sort_direction, SortDirection::Ascending);
        assert_eq!(s.process_table_hidden_columns, vec!["user".to_string()]);
        assert_eq!(s.display_mode, "amber");
        assert!(!s.uptime_visible);
    }

    #[test]
    fn unknown_sort_column_resets_pair() {
        let l =
            load_text(r#"{"schemaVersion":12,"processTableSortColumn":"gpu","processTableSortDirection":"ascending"}"#);
        assert_eq!(l.settings.process_table_sort_column, "memory");
        assert_eq!(l.settings.process_table_sort_direction, SortDirection::Descending);
    }

    #[test]
    fn device_selection_and_tree_keys() {
        let s = Settings::default();
        assert_eq!(s.performance_selected_device_kind, "cpu");
        assert_eq!(s.performance_selected_device_id, "");
        assert!(s.process_tree_enabled);
        let l = load_text(
            r#"{"schemaVersion":12,"performanceSelectedDeviceKind":"disk",
                "performanceSelectedDeviceId":"disk3","processTreeEnabled":false}"#,
        );
        assert!(l.errors.is_empty(), "{:?}", l.errors);
        assert_eq!(l.settings.performance_selected_device_kind, "disk");
        assert_eq!(l.settings.performance_selected_device_id, "disk3");
        assert!(!l.settings.process_tree_enabled);
        assert!(l.settings.extra.is_empty());
        let l = load_text(
            r#"{"schemaVersion":12,"performanceSelectedDeviceKind":5,
                "performanceSelectedDeviceId":[],"processTreeEnabled":"no"}"#,
        );
        assert_eq!(l.settings.performance_selected_device_kind, "cpu");
        assert_eq!(l.settings.performance_selected_device_id, "");
        assert!(l.settings.process_tree_enabled);
        assert_eq!(
            l.errors,
            vec![
                "performanceSelectedDeviceKind must be a string",
                "performanceSelectedDeviceId must be a string",
                "processTreeEnabled must be boolean",
            ]
        );
        let l = load_text(r#"{"schemaVersion":12,"performanceSelectedDeviceKind":""}"#);
        assert_eq!(l.settings.performance_selected_device_kind, "cpu");
        let s = Settings {
            performance_selected_device_kind: "network".into(),
            performance_selected_device_id: "en0".into(),
            process_tree_enabled: false,
            ..Settings::default()
        };
        let json = s.to_json();
        assert_eq!(json["performanceSelectedDeviceKind"], Json::from("network"));
        assert_eq!(json["performanceSelectedDeviceId"], Json::from("en0"));
        assert_eq!(json["processTreeEnabled"], Json::Bool(false));
        let back = Settings::from_json_text(&serde_json::to_vec(&json).unwrap()).unwrap();
        assert_eq!(back.settings, s);
    }

    #[test]
    fn legacy_keys() {
        let l = load_text(r#"{"schemaVersion":12,"highFrequencyVisuals":false,"visualBloom":false}"#);
        assert_eq!(l.settings.visual_frame_rate, 0);
        assert_eq!(l.settings.visual_bloom_level, 1);
        let l = load_text(r#"{"schemaVersion":12,"highFrequencyVisuals":true,"visualBloom":true}"#);
        assert_eq!(l.settings.visual_frame_rate, 60);
        assert_eq!(l.settings.visual_bloom_level, 11);
        let l = load_text(
            r#"{"schemaVersion":12,"visualFrameRate":30,"highFrequencyVisuals":false,
                "visualBloomLevel":3,"visualBloom":true}"#,
        );
        assert_eq!(l.settings.visual_frame_rate, 30);
        assert_eq!(l.settings.visual_bloom_level, 3);
        let l = load_text(r#"{"schemaVersion":12,"visualFrameRate":0}"#);
        assert_eq!(l.settings.visual_frame_rate, 0);
    }

    #[test]
    fn save_roundtrip_is_atomic_and_carries_extras() {
        let d = TempDir::new("save");
        let path = d.0.join("sub").join("settings.json");
        let mut s = Settings {
            update_speed: UpdateSpeed::Slow,
            graph_scroll: GraphScroll::Smooth,
            visual_frame_rate: 0,
            visual_bloom_level: 1,
            display_mode: "green".into(),
            process_table_hidden_columns: vec!["pid".into()],
            ..Settings::default()
        };
        s.extra.insert("hostKey".into(), Json::from("kept"));
        s.save(&path).unwrap();
        let written: Json = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["highFrequencyVisuals"], Json::Bool(false));
        assert_eq!(written["visualBloom"], Json::Bool(false));
        assert_eq!(written["schemaVersion"], Json::from(12));
        assert_eq!(written["hostKey"], Json::from("kept"));
        assert_eq!(written["graphScrollMode"], Json::from("smooth"));
        let l = Settings::load(&path);
        assert!(l.errors.is_empty(), "{:?}", l.errors);
        assert_eq!(l.settings, s);
        let names: Vec<String> = fs::read_dir(d.0.join("sub"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["settings.json".to_string()]);
        s.update_speed = UpdateSpeed::High;
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path).settings.update_speed, UpdateSpeed::High);
    }

    #[test]
    fn window_placements_round_trip_per_monitor_configuration() {
        let d = TempDir::new("placements");
        let path = d.0.join("settings.json");
        let mut s = Settings::default();
        let place = |x, y, maximized| WindowPlacement {
            position: Some((x, y)),
            width: 1280,
            height: 800,
            maximized,
        };
        s.window_placements
            .insert("A 2560x1440@0,0x1".into(), place(2600, -400, false));
        s.window_placements
            .insert("A 2560x1440@0,0x1|B 1440x2560@2560,-560x1".into(), place(40, 60, true));
        let hidden = WindowPlacement {
            position: None,
            ..place(0, 0, false)
        };
        s.window_placements.insert("wayland".into(), hidden);
        s.save(&path).unwrap();
        let l = Settings::load(&path);
        assert!(l.errors.is_empty(), "{:?}", l.errors);
        assert_eq!(l.settings.window_placements, s.window_placements);
        assert!(!l.settings.extra.contains_key("windowPlacements"), "a known key");
        assert_eq!(
            l.settings.window_placements["wayland"].position, None,
            "no position saved"
        );
        // a malformed entry is dropped alone; a wrong type is an error, never fatal
        let l = load_text(
            r#"{"schemaVersion":12,"windowPlacements":{"ok":{"x":1,"y":2,"width":3,"height":4},"bad":{"x":1,"y":2,"width":"3","height":4}}}"#,
        );
        assert_eq!(l.settings.window_placements.keys().collect::<Vec<_>>(), ["ok"]);
        assert!(!l.settings.window_placements["ok"].maximized);
        let l = load_text(r#"{"schemaVersion":12,"windowPlacements":[]}"#);
        assert!(l.settings.window_placements.is_empty());
        assert_eq!(l.errors.len(), 1, "{:?}", l.errors);
    }

    #[test]
    fn a_saved_pause_loads_as_medium() {
        let l = load_text(r#"{"schemaVersion":12,"updateSpeed":"paused"}"#);
        assert_eq!(l.settings.update_speed, UpdateSpeed::Medium);
        assert!(l.errors.is_empty(), "{:?}", l.errors);
        assert_eq!(
            load_text(r#"{"schemaVersion":12,"updateSpeed":"slow"}"#)
                .settings
                .update_speed,
            UpdateSpeed::Slow
        );
    }

    #[test]
    fn a_saved_dashed_lines_setting_is_dropped() {
        let l = load_text(r#"{"schemaVersion":12,"dashedSummaryGraphLines":true}"#);
        assert!(l.errors.is_empty(), "{:?}", l.errors);
        assert!(l.settings.to_json().get("dashedSummaryGraphLines").is_none());
    }

    #[test]
    fn window_opacity_is_kittys_by_default_and_kept_in_range() {
        assert_eq!(Settings::default().window_opacity, 85);
        assert_eq!(Settings::default().to_json()["windowOpacity"], 0.85);
        assert_eq!(
            load_text(r#"{"schemaVersion":12,"windowOpacity":0.6}"#)
                .settings
                .window_opacity,
            60
        );
        // out of range keeps the default; a non-number is an error
        assert_eq!(
            load_text(r#"{"schemaVersion":12,"windowOpacity":0.1}"#)
                .settings
                .window_opacity,
            85
        );
        let l = load_text(r#"{"schemaVersion":12,"windowOpacity":"x"}"#);
        assert_eq!((l.settings.window_opacity, l.errors.len()), (85, 1));
        let mut s = Settings::default();
        assert_eq!(Item::WindowTransparency.value(&s), "15 %");
        for _ in 0..3 {
            Item::WindowTransparency.adjust(&mut s, -1);
        }
        assert_eq!(s.window_opacity, 100);
        for _ in 0..20 {
            Item::WindowTransparency.adjust(&mut s, 1);
        }
        assert_eq!(s.window_opacity, 30);
    }

    #[test]
    fn transparency_off_the_five_percent_grid_steps_onto_it() {
        let mut s = Settings {
            window_opacity: 63,
            ..Settings::default()
        };
        Item::WindowTransparency.adjust(&mut s, 1);
        assert_eq!(s.window_opacity, 60);
        s.window_opacity = 63;
        Item::WindowTransparency.adjust(&mut s, -1);
        assert_eq!(s.window_opacity, 65);
        // a fraction from the file keeps its percent
        let l = load_text(r#"{"schemaVersion":12,"windowOpacity":0.63}"#);
        assert_eq!(l.settings.window_opacity, 63);
        assert_eq!(l.settings.to_json()["windowOpacity"], 0.63);
    }

    #[test]
    fn window_blur_is_off_by_default_and_kept_in_range() {
        assert_eq!(Settings::default().window_blur, 0);
        assert_eq!(Settings::default().to_json()["windowBlur"], 0);
        assert_eq!(Item::WindowBlur.value(&Settings::default()), "Off");
        assert_eq!(
            load_text(r#"{"schemaVersion":12,"windowBlur":4}"#).settings.window_blur,
            4
        );
        assert_eq!(
            load_text(r#"{"schemaVersion":12,"windowBlur":11}"#)
                .settings
                .window_blur,
            0
        );
        let mut s = Settings::default();
        for _ in 0..12 {
            Item::WindowBlur.adjust(&mut s, 1);
        }
        assert_eq!((s.window_blur, Item::WindowBlur.value(&s)), (10, "10 of 10".into()));
        for _ in 0..12 {
            Item::WindowBlur.adjust(&mut s, -1);
        }
        assert_eq!(s.window_blur, 0);
    }

    #[test]
    fn window_overrides_apply_in_range() {
        let mut s = Settings::default();
        assert!(s.apply_window_overrides(Some(37), Some(3)));
        assert_eq!((s.window_opacity, s.window_blur), (63, 3));
        assert!(s.apply_window_overrides(Some(99), Some(99)));
        assert_eq!((s.window_opacity, s.window_blur), (30, 10));
        assert!(!s.apply_window_overrides(None, None));
        assert_eq!((s.window_opacity, s.window_blur), (30, 10));
    }

    #[test]
    fn the_speed_setting_never_offers_paused() {
        let mut s = Settings::default();
        let mut seen = Vec::new();
        for _ in 0..SPEEDS.len() * 2 {
            Item::UpdateSpeed.adjust(&mut s, 1);
            seen.push(s.update_speed);
        }
        assert!(!seen.contains(&UpdateSpeed::Paused), "{seen:?}");
        assert!(SPEEDS.iter().all(|v| seen.contains(v)), "{seen:?}");
    }

    #[test]
    fn speed_stepping() {
        use UpdateSpeed::*;
        assert_eq!(step_speed(Medium, true), High);
        assert_eq!(step_speed(High, true), High);
        assert_eq!(step_speed(Medium, false), Normal);
        assert_eq!(step_speed(Slow, false), Slow);
        assert_eq!(step_speed(Paused, true), Slow);
        assert_eq!(step_speed(Paused, false), Slow);
        assert_eq!(speed_label(High), "Fast — 4/sec");
        assert_eq!(speed_label(Slow), "Slow — 0.5/sec");
        assert_eq!(speed_label(Paused), "Paused");
    }

    #[test]
    fn item_adjust() {
        let mut s = Settings::default();
        Item::DisplayMode.adjust(&mut s, 1);
        assert_eq!(s.display_mode, "mono");
        Item::DisplayMode.adjust(&mut s, -2);
        assert_eq!(s.display_mode, "purple");
        Item::VisualFrameRate.adjust(&mut s, 1);
        assert_eq!(s.visual_frame_rate, 0);
        Item::GraphPixelsPerUpdate.adjust(&mut s, 100);
        assert_eq!(s.graph_pixels_per_update, 32);
        Item::SmoothGraphCurves.adjust(&mut s, 1);
        assert!(!s.smooth_graph_curves);
        Item::DefaultPage.adjust(&mut s, 1);
        assert_eq!(s.default_page, "performance");
        Item::GraphScroll.adjust(&mut s, 1);
        assert_eq!(s.graph_scroll, GraphScroll::Smooth);
        assert_eq!(Item::GraphScroll.value(&s), "Smooth");
        Item::GraphScroll.adjust(&mut s, 1);
        assert_eq!(Item::GraphScroll.value(&s), "Efficient — 20/sec");
        Item::Theme.adjust(&mut s, -1);
        assert_eq!(s.theme, "glacier");
        assert_eq!(Item::Theme.value(&s), "Glacier");
        s.theme = "gone".into();
        assert_eq!(
            Item::Theme.value(&s),
            "Phosphor",
            "a missing theme shows as the default"
        );
        Item::Theme.adjust(&mut s, 1);
        assert_eq!(s.theme, "phosphor");
        assert_eq!(Item::all().count(), 24);
    }

    #[test]
    fn theme_arg_sets_a_known_theme_and_reports_an_unknown_one() {
        let mut l = Loaded::default();
        assert!(!apply_theme_arg(&mut l, None));
        assert!(apply_theme_arg(&mut l, Some("glacier")));
        assert_eq!(l.settings.theme, "glacier");
        assert!(!apply_theme_arg(&mut l, Some("nope")));
        assert_eq!(l.settings.theme, "glacier");
        assert_eq!(
            l.errors[0],
            "no theme \"nope\"; there are: phosphor, synthwave, glacier"
        );
    }

    #[test]
    fn theme_round_trips_and_keeps_an_unknown_id() {
        let mut s = Settings::default();
        assert_eq!(s.theme, "phosphor");
        s.theme = "mine".into();
        let back = Settings::from_json_text(s.to_json().to_string().as_bytes())
            .unwrap()
            .settings;
        assert_eq!(back.theme, "mine", "a theme file may come back");
    }
}
