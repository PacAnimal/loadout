//! Process table columns: ids, titles, widths, cell text.

use insider_core::processes::{ProcRow, SortColumn};
use insider_core::{State, Value};
use insider_render::format::{self, MISSING};

use crate::chrome::format_uptime;

/// Columns offered on macOS for v0.1, in display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Col {
    Name,
    Pid,
    User,
    Status,
    Cpu,
    Memory,
    Threads,
    DiskRead,
    DiskWrite,
    CpuTime,
    Started,
    Path,
}

impl Col {
    pub const ALL: [Col; 12] = [
        Col::Name,
        Col::Pid,
        Col::User,
        Col::Status,
        Col::Cpu,
        Col::Memory,
        Col::Threads,
        Col::DiskRead,
        Col::DiskWrite,
        Col::CpuTime,
        Col::Started,
        Col::Path,
    ];

    /// id used in `processTableHiddenColumns` / `processTableSortColumn`.
    pub fn id(self) -> &'static str {
        match self {
            Col::Name => "name",
            Col::Pid => "pid",
            Col::User => "user",
            Col::Status => "status",
            Col::Cpu => "cpu",
            Col::Memory => "memory",
            Col::Threads => "threads",
            Col::DiskRead => "diskRead",
            Col::DiskWrite => "diskWrite",
            Col::CpuTime => "cpuTime",
            Col::Started => "started",
            Col::Path => "path",
        }
    }

    pub fn from_id(id: &str) -> Option<Col> {
        Col::ALL.into_iter().find(|c| c.id() == id)
    }

    pub fn title(self) -> &'static str {
        match self {
            Col::Name => "Name",
            Col::Pid => "PID",
            Col::User => "User",
            Col::Status => "Status",
            Col::Cpu => "CPU %",
            Col::Memory => "Memory",
            Col::Threads => "Threads",
            Col::DiskRead => "Disk read",
            Col::DiskWrite => "Disk write",
            Col::CpuTime => "CPU time",
            Col::Started => "Started",
            Col::Path => "Path",
        }
    }

    /// minimum width in cells; Name and Path take the slack
    pub fn width(self) -> u16 {
        match self {
            Col::Name => 16,
            Col::Pid => 7,
            Col::User => 12,
            Col::Status => 10,
            Col::Cpu => 7,
            Col::Memory => 10,
            Col::Threads => 7,
            Col::DiskRead | Col::DiskWrite => 12,
            Col::CpuTime => 11,
            Col::Started => 17,
            Col::Path => 14,
        }
    }

    pub fn right_aligned(self) -> bool {
        !matches!(self, Col::Name | Col::User | Col::Status | Col::Started | Col::Path)
    }

    pub fn sort(self) -> Option<SortColumn> {
        Some(match self {
            Col::Name => SortColumn::Name,
            Col::Pid => SortColumn::Pid,
            Col::User => SortColumn::User,
            Col::Status => SortColumn::Status,
            Col::Cpu => SortColumn::Cpu,
            Col::Memory => SortColumn::Memory,
            Col::Threads => SortColumn::Threads,
            Col::DiskRead => SortColumn::DiskRead,
            Col::DiskWrite => SortColumn::DiskWrite,
            Col::CpuTime => SortColumn::CpuTime,
            Col::Started | Col::Path => return None,
        })
    }

    pub fn of_sort(sort: SortColumn) -> Col {
        Col::ALL
            .into_iter()
            .find(|c| c.sort() == Some(sort))
            .unwrap_or(Col::Memory)
    }

    /// text columns sort ascending first, numbers descending
    pub fn text_sort(self) -> bool {
        matches!(self, Col::Name | Col::User | Col::Status)
    }

    /// state of this column's value; `None` for columns that always have one
    pub fn state<'a>(self, row: &ProcRow<'a>) -> Option<&'a State> {
        let r = row.record;
        let m = row.metrics;
        Some(match self {
            Col::Name | Col::Pid | Col::Status => return None,
            Col::User => &r.user.state,
            Col::Cpu => &m.cpu_smoothed.state,
            Col::Memory => &r.mem.state,
            Col::Threads => &r.threads.state,
            Col::DiskRead => &r.io_read_bytes.state,
            Col::DiskWrite => &r.io_write_bytes.state,
            Col::CpuTime => &m.cpu_time_ns.state,
            Col::Started => &r.started_at_unix_ns.state,
            Col::Path => &r.path.state,
        })
    }

    pub fn text(self, row: &ProcRow<'_>) -> String {
        let r = row.record;
        let m = row.metrics;
        match self {
            Col::Name => shown(&r.name, String::clone),
            Col::Pid => r.pid.to_string(),
            Col::User => shown(&r.user, String::clone),
            Col::Status => r.status.label().to_string(),
            Col::Cpu => shown(&m.cpu_smoothed, |v| format::percent(*v)),
            Col::Memory => shown(&r.mem, |b| format::bytes(*b as f64)),
            Col::Threads => shown(&m.threads, u64::to_string),
            Col::DiskRead => shown(&m.disk_read_rate, |v| format::byte_rate(*v)),
            Col::DiskWrite => shown(&m.disk_write_rate, |v| format::byte_rate(*v)),
            Col::CpuTime => shown(&m.cpu_time_ns, |ns| duration(*ns)),
            Col::Started => shown(&r.started_at_unix_ns, |ns| utc(*ns)),
            Col::Path => shown(&r.path, String::clone),
        }
    }
}

/// Value text by state.
pub fn shown<T>(v: &Value<T>, f: impl FnOnce(&T) -> String) -> String {
    match &v.state {
        State::Ok => f(&v.value),
        State::Stale => format!("{} (stale)", f(&v.value)),
        State::NoBaseline | State::NotApplicable => MISSING.to_string(),
        State::AccessDenied => "Access denied".to_string(),
        State::Unavailable | State::NotSupported => "Unavailable".to_string(),
        State::Error(_) => "Error".to_string(),
    }
}

/// whether a field state means "this host has no such field"
pub fn absent(state: &State) -> bool {
    matches!(state, State::NotSupported | State::NotApplicable)
}

/// cpu time as `d:hh:mm:ss`
pub fn duration(ns: u64) -> String {
    format_uptime(ns / 1_000_000_000)
}

/// wall-clock start, UTC: `2026-11-15 22:48Z`
pub fn utc(unix_ns: u64) -> String {
    let secs = unix_ns / 1_000_000_000;
    let rem = secs % 86_400;
    // days → civil date (proleptic gregorian)
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}Z", rem / 3600, rem / 60 % 60)
}

/// `file://` URL for an absolute path, percent-encoding everything but unreserved bytes and `/`
pub fn file_url(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Fit order when the table is narrow: the most useful columns survive.
const PRIORITY: [Col; 12] = [
    Col::Name,
    Col::Pid,
    Col::Cpu,
    Col::Memory,
    Col::Status,
    Col::User,
    Col::Threads,
    Col::DiskRead,
    Col::DiskWrite,
    Col::CpuTime,
    Col::Started,
    Col::Path,
];

/// Places columns left to right within `width`, dropping low-priority columns that do not fit.
/// Returns `(column, x offset, width)` in display order.
pub fn layout(cols: &[Col], width: u16) -> Vec<(Col, u16, u16)> {
    let mut used: u16 = 0;
    let mut keep: Vec<Col> = Vec::new();
    for c in PRIORITY.into_iter().filter(|c| cols.contains(c)) {
        let gap = u16::from(!keep.is_empty());
        if keep.is_empty() || used + gap + c.width() <= width {
            used = (used + gap + c.width()).min(width);
            keep.push(c);
        }
    }
    let mut picked: Vec<(Col, u16)> = cols
        .iter()
        .filter(|c| keep.contains(c))
        .map(|&c| (c, c.width().min(width)))
        .collect();
    let mut extra = width.saturating_sub(used);
    let has_path = keep.contains(&Col::Path);
    if let Some((_, w)) = picked.iter_mut().find(|(c, _)| *c == Col::Name) {
        let add = if has_path {
            extra / 3
        } else {
            extra.min(40u16.saturating_sub(*w))
        };
        *w += add;
        extra -= add;
    }
    if let Some((_, w)) = picked.iter_mut().find(|(c, _)| *c == Col::Path) {
        *w += extra;
    }
    let mut x = 0;
    picked
        .into_iter()
        .map(|(c, w)| {
            let at = x;
            x += w + 1;
            (c, at, w)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_roundtrip() {
        for c in Col::ALL {
            assert_eq!(Col::from_id(c.id()), Some(c));
        }
        for id in crate::settings::SORT_COLUMNS {
            assert!(Col::from_id(id).and_then(Col::sort).is_some(), "{id}");
        }
    }

    #[test]
    fn utc_dates() {
        assert_eq!(utc(0), "1970-01-01 00:00Z");
        assert_eq!(utc(1_709_210_096 * 1_000_000_000), "2024-02-29 12:34Z");
    }

    #[test]
    fn urls_are_encoded() {
        assert_eq!(file_url("/Applications/A B.app"), "file:///Applications/A%20B.app");
    }

    #[test]
    fn layout_fits_width() {
        let l = layout(&Col::ALL, 78);
        let last = l.last().unwrap();
        assert!(last.1 + last.2 <= 78);
        assert_eq!(l[0].0, Col::Name);
        let wide = layout(&Col::ALL, 198);
        assert!(wide.iter().any(|(c, _, _)| *c == Col::Path));
        let end = wide.last().unwrap();
        assert_eq!(end.1 + end.2, 198);
    }
}
