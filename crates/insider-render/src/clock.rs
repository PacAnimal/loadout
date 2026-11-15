//! Graph clock: the displayed "now" that scrolls graphs between samples.

const NS_PER_MS: u64 = 1_000_000;
const SNAP_GAP_NS: u64 = 8_000_000_000;
const RECENT_SAMPLES: usize = 4;

/// Sample clock speed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateSpeed {
    /// "Fast", 250 ms.
    High,
    /// "High", 500 ms (default).
    #[default]
    Medium,
    /// "Normal", 1000 ms.
    Normal,
    /// "Slow", 2000 ms.
    Slow,
    /// "Paused", no timed samples.
    Paused,
}

impl UpdateSpeed {
    /// Parses the stored settings token; unknown tokens keep the default.
    pub fn from_token(token: &str) -> Self {
        match token {
            "high" => Self::High,
            "medium" => Self::Medium,
            "normal" => Self::Normal,
            "slow" => Self::Slow,
            "paused" => Self::Paused,
            _ => Self::default(),
        }
    }

    pub fn token(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Normal => "normal",
            Self::Slow => "slow",
            Self::Paused => "paused",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::High => "Fast",
            Self::Medium => "High",
            Self::Normal => "Normal",
            Self::Slow => "Slow",
            Self::Paused => "Paused",
        }
    }

    /// Sample interval in ns; `None` when paused.
    pub fn sample_interval_ns(self) -> Option<u64> {
        match self {
            Self::High => Some(250 * NS_PER_MS),
            Self::Medium => Some(500 * NS_PER_MS),
            Self::Normal => Some(1000 * NS_PER_MS),
            Self::Slow => Some(2000 * NS_PER_MS),
            Self::Paused => None,
        }
    }

    /// Interval used for graph geometry: a paused graph uses the `normal` interval.
    pub fn graph_interval_ns(self) -> u64 {
        self.sample_interval_ns().unwrap_or(1000 * NS_PER_MS)
    }
}

/// Normalises a stored `visualFrameRate`: 0, 15, 30, 60; anything else is 60.
pub fn visual_frame_rate(raw: u32) -> u32 {
    match raw {
        0 | 15 | 30 | 60 => raw,
        _ => 60,
    }
}

/// Clamps `graphPixelsPerUpdate` to 1–32.
pub fn pixels_per_update(raw: u32) -> u32 {
    raw.clamp(1, 32)
}

/// `nsPerPixel = max(1, T / P)`.
pub fn ns_per_pixel(interval_ns: u64, pixels_per_update: u32) -> u64 {
    (interval_ns / u64::from(pixels_per_update.max(1))).max(1)
}

/// Graph clock tick interval in ms, `None` when the visual rate is 0.
pub fn tick_interval_ms(fps: u32, ns_per_pixel: u64) -> Option<f64> {
    if fps == 0 {
        return None;
    }
    let base = 1000u32.div_ceil(fps) as f64;
    let half_step_ms = ns_per_pixel as f64 / 2_000_000.0;
    if base < half_step_ms {
        Some(half_step_ms.min(67.0))
    } else {
        Some(base)
    }
}

/// The scrolling clock. Pure: the caller supplies monotonic ns.
#[derive(Debug, Clone)]
pub struct GraphClock {
    interval_ns: u64,
    pixels_per_update: u32,
    fps: u32,
    shown: u64,
    target: u64,
    last_painted: u64,
    recent: [u64; RECENT_SAMPLES],
    recent_len: usize,
    last_tick: Option<u64>,
    running: bool,
    visible: bool,
}

impl GraphClock {
    pub fn new(interval_ns: u64, pixels_per_update: u32, fps: u32) -> Self {
        Self {
            interval_ns,
            pixels_per_update: self::pixels_per_update(pixels_per_update),
            fps: visual_frame_rate(fps),
            shown: 0,
            target: 0,
            last_painted: 0,
            recent: [0; RECENT_SAMPLES],
            recent_len: 0,
            last_tick: None,
            running: false,
            visible: true,
        }
    }

    pub fn shown(&self) -> u64 {
        self.shown
    }

    pub fn target(&self) -> u64 {
        self.target
    }

    pub fn last_painted(&self) -> u64 {
        self.last_painted
    }

    pub fn fps(&self) -> u32 {
        self.fps
    }

    pub fn interval_ns(&self) -> u64 {
        self.interval_ns
    }

    /// Whether the tick timer should be armed.
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// The last (up to 4) sample timestamps accepted, oldest first.
    pub fn recent_samples(&self) -> &[u64] {
        &self.recent[..self.recent_len]
    }

    pub fn ns_per_pixel(&self) -> u64 {
        ns_per_pixel(self.interval_ns, self.pixels_per_update)
    }

    /// Current tick interval in ms, `None` when the visual rate is 0.
    pub fn tick_interval_ms(&self) -> Option<f64> {
        tick_interval_ms(self.fps, self.ns_per_pixel())
    }

    pub fn set_interval_ns(&mut self, interval_ns: u64) {
        self.interval_ns = interval_ns;
    }

    pub fn set_pixels_per_update(&mut self, pixels: u32) {
        self.pixels_per_update = self::pixels_per_update(pixels);
    }

    pub fn set_fps(&mut self, fps: u32) {
        self.fps = visual_frame_rate(fps);
        if self.fps == 0 {
            self.snap();
        }
    }

    /// Stops the timer while no graph is visible; resumes it when one is. Without a time source the
    /// first tick after a resume only seeds the tick clock; prefer [`GraphClock::set_visible_at`].
    pub fn set_visible(&mut self, visible: bool) {
        self.set_visible_inner(visible, None);
    }

    /// [`GraphClock::set_visible`] with the monotonic time of the change, so the first tick has a real dt.
    pub fn set_visible_at(&mut self, visible: bool, now_ns: u64) {
        self.set_visible_inner(visible, Some(now_ns));
    }

    fn set_visible_inner(&mut self, visible: bool, now_ns: Option<u64>) {
        self.visible = visible;
        if !visible {
            self.stop();
        } else if self.shown < self.target && self.fps != 0 && !self.running {
            self.running = true;
            self.last_tick = now_ns;
        }
    }

    /// Feeds a new sample timestamp. Returns true when `shown` snapped (the caller repaints).
    /// Sample timestamps are monotonic, so `ts` also seeds the tick clock on restart.
    pub fn on_sample(&mut self, ts: u64) -> bool {
        self.on_sample_at(ts, ts)
    }

    /// [`GraphClock::on_sample`] with the monotonic time the sample arrived, used to seed the tick
    /// clock when the timer restarts.
    pub fn on_sample_at(&mut self, ts: u64, now_ns: u64) -> bool {
        // step 1: samples closer than T to the previous one do not enter the recent buffer
        let close = self
            .recent_samples()
            .last()
            .is_some_and(|&prev| ts.saturating_sub(prev) < self.interval_ns);
        if !close {
            if self.recent_len == RECENT_SAMPLES {
                self.recent.rotate_left(1);
                self.recent[RECENT_SAMPLES - 1] = ts;
            } else {
                self.recent[self.recent_len] = ts;
                self.recent_len += 1;
            }
        }
        // step 2
        self.target = self.target.max(ts);
        // step 3
        if self.shown == 0 || self.fps == 0 || self.target - self.shown > SNAP_GAP_NS {
            self.snap();
            return true;
        }
        if self.shown < self.target && self.visible && !self.running {
            self.running = true;
            self.last_tick = Some(now_ns);
        }
        false
    }

    /// Advances the clock to monotonic time `now_ns`. Returns true when a repaint is due.
    pub fn tick(&mut self, now_ns: u64) -> bool {
        let dt = self.last_tick.map_or(0, |prev| now_ns.saturating_sub(prev));
        self.last_tick = Some(now_ns);
        self.shown += dt.min(self.target.saturating_sub(self.shown));
        let repaint = self.shown.saturating_sub(self.last_painted) >= self.ns_per_pixel();
        if repaint {
            self.last_painted = self.shown;
        }
        if self.shown >= self.target {
            self.stop();
        }
        repaint
    }

    fn snap(&mut self) {
        self.shown = self.target;
        self.last_painted = self.shown;
        self.stop();
    }

    fn stop(&mut self) {
        self.running = false;
        self.last_tick = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = NS_PER_MS;
    const S: u64 = 1000 * MS;

    #[test]
    fn ns_per_pixel_floor_is_one() {
        assert_eq!(ns_per_pixel(500 * MS, 16), 31_250_000);
        assert_eq!(ns_per_pixel(10, 32), 1);
        assert_eq!(ns_per_pixel(0, 16), 1);
    }

    #[test]
    fn update_speed_intervals_and_tokens() {
        assert_eq!(UpdateSpeed::High.sample_interval_ns(), Some(250 * MS));
        assert_eq!(UpdateSpeed::Medium.label(), "High");
        assert_eq!(UpdateSpeed::Paused.graph_interval_ns(), S);
        assert_eq!(UpdateSpeed::from_token("bogus"), UpdateSpeed::Medium);
        assert_eq!(visual_frame_rate(45), 60);
        assert_eq!(visual_frame_rate(0), 0);
    }

    #[test]
    fn first_sample_snaps() {
        let mut c = GraphClock::new(S, 16, 60);
        assert!(c.on_sample(10 * S));
        assert_eq!(c.shown(), 10 * S);
        assert!(!c.is_running());
    }

    #[test]
    fn zero_fps_always_snaps() {
        let mut c = GraphClock::new(S, 16, 0);
        c.on_sample(10 * S);
        assert!(c.on_sample(11 * S));
        assert_eq!(c.shown(), 11 * S);
    }

    #[test]
    fn large_gap_snaps() {
        let mut c = GraphClock::new(S, 16, 60);
        c.on_sample(10 * S);
        assert!(c.on_sample(19 * S));
        assert_eq!(c.shown(), 19 * S);
        assert!(!c.on_sample(20 * S));
        assert_eq!(c.shown(), 19 * S);
    }

    #[test]
    fn close_samples_skip_buffer_but_move_target() {
        let mut c = GraphClock::new(S, 16, 60);
        c.on_sample(10 * S);
        c.on_sample(10 * S + 500 * MS);
        assert_eq!(c.target(), 10 * S + 500 * MS);
        assert_eq!(c.recent_samples().len(), 1);
    }

    #[test]
    fn jittered_samples_keep_scrolling() {
        // deltas slightly below T must not freeze the graph
        let mut c = GraphClock::new(S, 16, 60);
        c.on_sample(10 * S);
        let mut ts = 10 * S;
        for _ in 0..5 {
            ts += S - 3 * MS;
            c.on_sample_at(ts, ts);
            assert_eq!(c.target(), ts);
            assert!(c.is_running());
            c.tick(ts + S);
            assert_eq!(c.shown(), ts);
        }
    }

    #[test]
    fn restart_seeds_tick_clock() {
        let mut c = GraphClock::new(S, 16, 60);
        c.on_sample(10 * S);
        c.on_sample_at(11 * S, 50 * S);
        // first tick after restart already advances by the real dt
        assert!(c.tick(50 * S + 100 * MS));
        assert_eq!(c.shown(), 10 * S + 100 * MS);
    }

    #[test]
    fn keeps_last_four_samples() {
        let mut c = GraphClock::new(S, 16, 60);
        for i in 1..=6 {
            c.on_sample(i * S);
        }
        assert_eq!(c.recent_samples(), &[3 * S, 4 * S, 5 * S, 6 * S]);
    }

    #[test]
    fn catches_up_without_passing_target() {
        let mut c = GraphClock::new(S, 16, 60);
        c.on_sample(10 * S);
        c.on_sample(11 * S);
        assert!(c.is_running());
        c.tick(11 * S + 400 * MS);
        assert_eq!(c.shown(), 10 * S + 400 * MS);
        c.tick(16 * S);
        assert_eq!(c.shown(), 11 * S);
        assert!(!c.is_running());
    }

    #[test]
    fn repaints_in_whole_pixel_steps() {
        // T = 1 s, P = 16 -> 62.5 ms per pixel
        let mut c = GraphClock::new(S, 16, 60);
        c.on_sample(10 * S);
        c.on_sample(11 * S);
        let t0 = 11 * S;
        assert!(!c.tick(t0));
        assert!(!c.tick(t0 + 30 * MS));
        assert!(!c.tick(t0 + 60 * MS));
        assert!(c.tick(t0 + 63 * MS));
        assert_eq!(c.last_painted(), 10 * S + 63 * MS);
        assert!(!c.tick(t0 + 100 * MS));
        assert!(c.tick(t0 + 130 * MS));
    }

    #[test]
    fn stops_when_caught_up_and_restarts_on_sample() {
        let mut c = GraphClock::new(S, 16, 60);
        c.on_sample(10 * S);
        c.on_sample(11 * S);
        c.tick(13 * S);
        assert!(!c.is_running());
        c.on_sample(12 * S);
        assert!(c.is_running());
    }

    #[test]
    fn hidden_graph_stops_timer() {
        let mut c = GraphClock::new(S, 16, 60);
        c.on_sample(10 * S);
        c.on_sample(11 * S);
        c.set_visible(false);
        assert!(!c.is_running());
        c.set_visible_at(true, 20 * S);
        assert!(c.is_running());
        c.tick(20 * S + 200 * MS);
        assert_eq!(c.shown(), 10 * S + 200 * MS);
    }

    #[test]
    fn tick_interval_formula() {
        assert_eq!(tick_interval_ms(0, 1), None);
        // 60 fps -> base 17 ms; 31.25 ms per pixel -> half step 15.6 ms, base wins
        assert_eq!(tick_interval_ms(60, 31_250_000), Some(17.0));
        // half step 40 ms > base 17 ms
        assert_eq!(tick_interval_ms(60, 80_000_000), Some(40.0));
        // half step 250 ms capped at 67 ms
        assert_eq!(tick_interval_ms(60, 500_000_000), Some(67.0));
        assert_eq!(tick_interval_ms(30, 1), Some(34.0));
        assert_eq!(tick_interval_ms(15, 1), Some(67.0));
    }
}
