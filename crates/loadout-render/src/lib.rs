//! Framework-neutral rendering for loadout: graph clock, time → x, path construction, meter
//! geometry, VFD colours, number formatting and a tiny-skia rasteriser producing straight RGBA8.

pub mod clock;
pub mod color;
pub mod format;
pub mod meter;
pub mod path;
pub mod raster;
pub mod timex;

pub use clock::{GraphClock, graph_interval_ns};
pub use color::{DisplayTint, Palette, Rgba, ThemeRoles, VfdColors, VfdTextColor, bloom_multiplier};
pub use meter::{Orientation, Rect, SegmentLayout, lit_count, segment_count};
pub use path::{AxisRange, GraphGeometry, PathCmd, PlotRect, Point, SeriesPath, build_series_path, memory_range_for};
pub use raster::{
    DownwardBloom, GraphSpec, MeterSpec, RgbaImage, SeriesSpec, apply_scanlines, render_graph, render_graph_into,
    render_meter, render_meter_into, render_skin_meter,
};
pub use timex::TimeMap;
