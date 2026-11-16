//! Number formatting.

/// Shown for a missing reading on tiles.
pub const MISSING: &str = "\u{2014}";

const BYTE_UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];

/// Byte quantity, base 1024, one decimal from KB.
pub fn bytes(v: f64) -> String {
    if !v.is_finite() || v <= 0.0 {
        return "0 B".to_string();
    }
    if v < 1024.0 {
        return format!("{v:.0} B");
    }
    let (scaled, unit) = scale(v, 1024.0);
    format!("{scaled:.1} {}", BYTE_UNITS[unit])
}

// divides by `base` while ≥ base, at most 4 times
fn scale(mut v: f64, base: f64) -> (f64, usize) {
    let mut unit = 0;
    while v >= base && unit < 4 {
        v /= base;
        unit += 1;
    }
    (v, unit)
}

// decimals by magnitude.
fn magnitude(v: f64) -> String {
    if v >= 100.0 {
        format!("{v:.0}")
    } else if v >= 10.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

fn scaled_rate(v: f64, base: f64, units: [&str; 5]) -> String {
    if !v.is_finite() || v <= 0.0 {
        return format!("0 {}", units[0]);
    }
    if v < base {
        return format!("{v:.0} {}", units[0]);
    }
    let (scaled, unit) = scale(v, base);
    format!("{} {}", magnitude(scaled), units[unit])
}

/// Byte rate, base 1024.
pub fn byte_rate(bytes_per_sec: f64) -> String {
    scaled_rate(bytes_per_sec, 1024.0, ["B/sec", "KB/sec", "MB/sec", "GB/sec", "TB/sec"])
}

/// Bit rate from bytes per second, base 1000.
pub fn bit_rate(bytes_per_sec: f64) -> String {
    scaled_rate(bytes_per_sec * 8.0, 1000.0, ["bps", "Kbps", "Mbps", "Gbps", "Tbps"])
}

/// Network rate in the selected mode.
pub fn network_rate(bytes_per_sec: f64, bits: bool) -> String {
    if bits {
        bit_rate(bytes_per_sec)
    } else {
        byte_rate(bytes_per_sec)
    }
}

/// A byte rate (`None`, disks) or a network rate in the selected mode (`Some(bits)`).
pub fn rate(bytes_per_sec: f64, network_bits: Option<bool>) -> String {
    match network_bits {
        Some(bits) => network_rate(bytes_per_sec, bits),
        None => byte_rate(bytes_per_sec),
    }
}

/// "Scale <rate>" label.
pub fn network_scale_label(scale_bytes_per_sec: f64) -> String {
    format!("Scale {}", byte_rate(scale_bytes_per_sec))
}

/// Utilisation text, one decimal: `42.5%`.
pub fn percent(v: f64) -> String {
    let v = if v.is_finite() { v } else { 0.0 };
    format!("{v:.1}%")
}

/// Integer percent for big numbers, rounded half away from zero.
pub fn percent_int(v: f64) -> String {
    let v = if v.is_finite() { v } else { 0.0 };
    format!("{}%", v.round() as i64)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TemperatureUnit {
    #[default]
    Celsius,
    Fahrenheit,
}

/// `F = C × 9/5 + 32`.
pub fn celsius_to_fahrenheit(c: f64) -> f64 {
    c * 9.0 / 5.0 + 32.0
}

/// Temperature from °C, one decimal; `None` → `—`.
pub fn temperature(celsius: Option<f64>, unit: TemperatureUnit) -> String {
    let Some(c) = celsius else {
        return MISSING.to_string();
    };
    let c = if c.is_finite() { c } else { 0.0 };
    match unit {
        TemperatureUnit::Celsius => format!("{c:.1} \u{b0}C"),
        TemperatureUnit::Fahrenheit => format!("{:.1} \u{b0}F", celsius_to_fahrenheit(c)),
    }
}

/// Temperature meter fill 0–1 from °C (scale stays °C).
pub fn temperature_fill(celsius: f64) -> f64 {
    if celsius.is_finite() {
        (celsius / 110.0).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Two decimals below 10, one from 10, with a suffix; non-finite → 0.
pub fn sensor_value(v: Option<f64>, suffix: &str) -> String {
    let Some(v) = v else {
        return MISSING.to_string();
    };
    let v = if v.is_finite() { v } else { 0.0 };
    if v.abs() < 10.0 {
        format!("{v:.2} {suffix}")
    } else {
        format!("{v:.1} {suffix}")
    }
}

/// Power in W.
pub fn power(watts: Option<f64>) -> String {
    sensor_value(watts, "W")
}

/// Duration in ms.
pub fn millis(ms: Option<f64>) -> String {
    sensor_value(ms, "ms")
}

// base-1000 steps through four units with the magnitude rule (decimals per step inferred)
fn si4(v: f64, units: [&str; 4]) -> String {
    let v = if v.is_finite() && v > 0.0 { v } else { 0.0 };
    if v < 1000.0 {
        return format!("{v:.0} {}", units[0]);
    }
    let mut v = v;
    let mut unit = 0;
    while v >= 1000.0 && unit < 3 {
        v /= 1000.0;
        unit += 1;
    }
    format!("{} {}", magnitude(v), units[unit])
}

/// Frequency in Hz → Hz/kHz/MHz/GHz.
pub fn frequency(hz: f64) -> String {
    si4(hz, ["Hz", "kHz", "MHz", "GHz"])
}

/// Link speed in bits per second → b/s … Gb/s.
pub fn link_speed(bits_per_sec: f64) -> String {
    si4(bits_per_sec, ["b/s", "Kb/s", "Mb/s", "Gb/s"])
}

/// PCIe transfer rate in transfers per second → T/s … GT/s.
pub fn transfer_rate(per_sec: f64) -> String {
    si4(per_sec, ["T/s", "kT/s", "MT/s", "GT/s"])
}

/// Sample rate label from an interval in ms: `4/sec`, `0.5/sec`.
pub fn update_rate(interval_ms: u64) -> String {
    if interval_ms == 0 {
        return "0/sec".to_string();
    }
    let rate = 1000.0 / interval_ms as f64;
    let mut s = format!("{rate:.2}");
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    format!("{s}/sec")
}

/// Frame rate label `<n> fps`.
pub fn frame_rate(fps: u32) -> String {
    format!("{fps} fps")
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * KIB;
    const GIB: f64 = MIB * KIB;
    const TIB: f64 = GIB * KIB;

    #[test]
    fn byte_quantities() {
        assert_eq!(bytes(0.0), "0 B");
        assert_eq!(bytes(-5.0), "0 B");
        assert_eq!(bytes(f64::NAN), "0 B");
        assert_eq!(bytes(f64::INFINITY), "0 B");
        assert_eq!(bytes(512.0), "512 B");
        assert_eq!(bytes(1023.0), "1023 B");
        assert_eq!(bytes(1024.0), "1.0 KB");
        assert_eq!(bytes(1536.0), "1.5 KB");
        assert_eq!(bytes(26.9 * GIB), "26.9 GB");
        assert_eq!(bytes(28.9 * GIB), "28.9 GB");
        assert_eq!(bytes(2.0 * TIB), "2.0 TB");
        assert_eq!(bytes(2048.0 * TIB), "2048.0 TB");
    }

    #[test]
    fn byte_rates() {
        assert_eq!(byte_rate(0.0), "0 B/sec");
        assert_eq!(byte_rate(f64::NAN), "0 B/sec");
        assert_eq!(byte_rate(-1.0), "0 B/sec");
        assert_eq!(byte_rate(1000.0), "1000 B/sec");
        assert_eq!(byte_rate(512.0 * KIB), "512 KB/sec");
        assert_eq!(byte_rate(42.5 * MIB), "42.5 MB/sec");
        assert_eq!(byte_rate(3.15 * GIB), "3.15 GB/sec");
        assert_eq!(byte_rate(5000.0 * TIB), "5000 TB/sec");
        assert_eq!(network_scale_label(65_536.0), "Scale 64.0 KB/sec");
    }

    #[test]
    fn bit_rates() {
        assert_eq!(bit_rate(0.0), "0 bps");
        assert_eq!(bit_rate(f64::NAN), "0 bps");
        assert_eq!(bit_rate(100.0), "800 bps");
        assert_eq!(bit_rate(125.0), "1.00 Kbps");
        assert_eq!(bit_rate(12_500_000.0), "100 Mbps");
        assert_eq!(bit_rate(5_312_500.0), "42.5 Mbps");
        assert_eq!(network_rate(125.0, false), "125 B/sec");
    }

    #[test]
    fn rate_picks_the_unit() {
        assert_eq!(rate(2048.0, None), byte_rate(2048.0));
        assert_eq!(rate(125.0, Some(true)), "1.00 Kbps");
        assert_eq!(rate(125.0, Some(false)), "125 B/sec");
    }

    #[test]
    fn percentages() {
        assert_eq!(percent(42.46), "42.5%");
        assert_eq!(percent(100.0), "100.0%");
        assert_eq!(percent_int(42.5), "43%");
        assert_eq!(percent_int(42.4), "42%");
        assert_eq!(percent_int(-0.5), "-1%");
    }

    #[test]
    fn temperatures() {
        assert_eq!(temperature(Some(45.26), TemperatureUnit::Celsius), "45.3 °C");
        assert_eq!(temperature(Some(100.0), TemperatureUnit::Fahrenheit), "212.0 °F");
        assert_eq!(temperature(Some(0.0), TemperatureUnit::Fahrenheit), "32.0 °F");
        assert_eq!(temperature(None, TemperatureUnit::Celsius), "—");
        assert_eq!(temperature_fill(55.0), 0.5);
        assert_eq!(temperature_fill(200.0), 1.0);
    }

    #[test]
    fn power_and_sensors() {
        assert_eq!(power(Some(3.15)), "3.15 W");
        assert_eq!(power(Some(42.5)), "42.5 W");
        assert_eq!(power(None), "—");
        assert_eq!(power(Some(f64::NAN)), "0.00 W");
        assert_eq!(millis(Some(12.34)), "12.3 ms");
        assert_eq!(sensor_value(Some(1.5), "V"), "1.50 V");
    }

    #[test]
    fn frequencies_and_links() {
        assert_eq!(frequency(50.0), "50 Hz");
        assert_eq!(frequency(3_200_000_000.0), "3.20 GHz");
        assert_eq!(frequency(800_000_000.0), "800 MHz");
        assert_eq!(link_speed(1e9), "1.00 Gb/s");
        assert_eq!(link_speed(100e6), "100 Mb/s");
        assert_eq!(transfer_rate(16e9), "16.0 GT/s");
    }

    #[test]
    fn update_rates() {
        assert_eq!(update_rate(250), "4/sec");
        assert_eq!(update_rate(500), "2/sec");
        assert_eq!(update_rate(1000), "1/sec");
        assert_eq!(update_rate(2000), "0.5/sec");
        assert_eq!(frame_rate(60), "60 fps");
    }
}
