//! Process table model: identity, rows, sorting, filtering, top-N, tree, rank glow.
//!

use std::cmp::Ordering;
use std::collections::HashMap;

use crate::derive::{Derived, ProcMetrics};
use crate::raw::ProcessRecord;
use crate::snapshot::Snapshot;
use crate::value::Value;

/// Rows per top-N list.
pub const TOP_N: usize = 15;
/// Exited rows are kept this long.
pub const EXITED_RETENTION_NS: u64 = 5_000_000_000;
/// Initial alpha of an exited row's fading wash.
pub const EXITED_PEAK_ALPHA: f64 = 0.3;
/// Rank glow window: the top 10 by rank.
pub const RANK_GLOW_TOP: usize = 10;
// a subtle text tint instead of a full row wash, so reshuffles do not strobe
pub const RANK_GLOW_ALPHA: f64 = 0.35;
// 1.5 s fade (spec: 1.3 s)
pub const RANK_GLOW_DURATION_NS: u64 = 1_500_000_000;
// ranks a row must climb (and hold for two samples) to glow
pub const RANK_GLOW_CLIMB: usize = 3;
// a row glows at most once per 10 s
pub const RANK_GLOW_COOLDOWN_NS: u64 = 10_000_000_000;

/// Process identity: (PID, start time); ordered by PID, then start time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProcKey {
    pub pid: u32,
    pub start_time: u64,
}

impl ProcKey {
    pub fn of(record: &ProcessRecord) -> Self {
        ProcKey {
            pid: record.pid,
            start_time: record.start_time,
        }
    }
}

/// One table row: the raw record, its derived metrics, and the exit time for retained exited rows.
#[derive(Clone, Copy, Debug)]
pub struct ProcRow<'a> {
    pub record: &'a ProcessRecord,
    pub metrics: &'a ProcMetrics,
    pub exited_at_ns: Option<u64>,
}

impl ProcRow<'_> {
    pub fn key(&self) -> ProcKey {
        self.metrics.key
    }

    pub fn is_exited(&self) -> bool {
        self.exited_at_ns.is_some()
    }

    /// Wash alpha of an exited row at `now_ns`: 0.3 fading to 0 over 5 s; 0 for live rows.
    pub fn exited_alpha(&self, now_ns: u64) -> f64 {
        match self.exited_at_ns {
            Some(t) => fade(EXITED_PEAK_ALPHA, now_ns.saturating_sub(t), EXITED_RETENTION_NS),
            None => 0.0,
        }
    }
}

fn fade(peak: f64, elapsed_ns: u64, duration_ns: u64) -> f64 {
    if elapsed_ns >= duration_ns {
        0.0
    } else {
        peak * (1.0 - elapsed_ns as f64 / duration_ns as f64)
    }
}

/// Live rows (aligned with the snapshot's records) followed by retained exited rows.
///
/// `include_exited` is the `showExitedProcesses` setting; `hide_pid` removes a PID (own process
/// unless `showSelfInReports`).
pub fn rows<'a>(
    snapshot: &'a Snapshot,
    derived: &'a Derived,
    include_exited: bool,
    hide_pid: Option<u32>,
) -> Vec<ProcRow<'a>> {
    let live = snapshot
        .process_records()
        .iter()
        .zip(&derived.processes)
        .map(|(record, metrics)| ProcRow {
            record,
            metrics,
            exited_at_ns: None,
        });
    let exited = derived.exited.iter().filter(move |_| include_exited).map(|e| ProcRow {
        record: &e.record,
        metrics: &e.metrics,
        exited_at_ns: Some(e.exited_at_ns),
    });
    live.chain(exited).filter(|r| Some(r.record.pid) != hide_pid).collect()
}

/// Sortable columns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SortColumn {
    Pid,
    Name,
    User,
    Status,
    Cpu,
    #[default]
    Memory,
    DiskRead,
    DiskWrite,
    Threads,
    CpuTime,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SortDirection {
    Ascending,
    #[default]
    Descending,
}

/// Sort column + direction; default memory, descending.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Sort {
    pub column: SortColumn,
    pub direction: SortDirection,
}

enum Key<'a> {
    Num(Option<f64>),
    Text(Option<&'a str>),
}

fn sort_key<'a>(row: &ProcRow<'a>, column: SortColumn, smoothed: bool) -> Key<'a> {
    let r = row.record;
    let m = row.metrics;
    match column {
        SortColumn::Pid => Key::Num(Some(r.pid as f64)),
        SortColumn::Name => Key::Text(r.name.shown_ref().map(String::as_str)),
        SortColumn::User => Key::Text(r.user.shown_ref().map(String::as_str)),
        SortColumn::Status => Key::Text(Some(r.status.label())),
        SortColumn::Cpu if smoothed => Key::Num(m.cpu_smoothed.shown()),
        SortColumn::Cpu => Key::Num(m.cpu.shown()),
        SortColumn::Memory => Key::Num(r.mem.shown().map(|b| b as f64)),
        SortColumn::DiskRead => Key::Num(m.disk_read_rate.shown()),
        SortColumn::DiskWrite => Key::Num(m.disk_write_rate.shown()),
        SortColumn::Threads => Key::Num(m.threads.shown().map(|t| t as f64)),
        SortColumn::CpuTime => Key::Num(m.cpu_time_ns.shown().map(|ns| ns as f64)),
    }
}

/// Orders two rows: by column value in the chosen direction, values without a number (states other
/// than `ok` / `stale`) last in either direction, ties by PID ascending (then start time). Text
/// compares case-insensitively.
pub fn compare_rows(a: &ProcRow<'_>, b: &ProcRow<'_>, sort: Sort, smoothed: bool) -> Ordering {
    let by_value = match (sort_key(a, sort.column, smoothed), sort_key(b, sort.column, smoothed)) {
        (Key::Num(x), Key::Num(y)) => cmp_option(x, y, sort.direction, |x, y| x.total_cmp(y)),
        (Key::Text(x), Key::Text(y)) => cmp_option(x, y, sort.direction, cmp_text),
        _ => Ordering::Equal,
    };
    by_value.then_with(|| a.key().cmp(&b.key()))
}

fn cmp_text(a: &&str, b: &&str) -> Ordering {
    let la = a.chars().flat_map(char::to_lowercase);
    let lb = b.chars().flat_map(char::to_lowercase);
    la.cmp(lb).then_with(|| a.cmp(b))
}

fn cmp_option<T>(a: Option<T>, b: Option<T>, dir: SortDirection, cmp: impl Fn(&T, &T) -> Ordering) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => match dir {
            SortDirection::Ascending => cmp(&x, &y),
            SortDirection::Descending => cmp(&y, &x),
        },
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// Sorts rows in place. `smoothed` = `smoothProcessCPU` (CPU sorts by the smoothed value).
pub fn sort_rows(rows: &mut [ProcRow<'_>], sort: Sort, smoothed: bool) {
    rows.sort_by(|a, b| compare_rows(a, b, sort, smoothed));
}

/// Filter box match: substring of name, user or PID; case-insensitive. Empty text matches all.
pub fn matches_filter(record: &ProcessRecord, text: &str) -> bool {
    let needle = text.trim().to_lowercase();
    if needle.is_empty() {
        return true;
    }
    let hit = |v: &Value<String>| v.shown_ref().is_some_and(|s| s.to_lowercase().contains(&needle));
    hit(&record.name) || hit(&record.user) || record.pid.to_string().contains(&needle)
}

pub fn filter_rows<'a>(rows: Vec<ProcRow<'a>>, text: &str) -> Vec<ProcRow<'a>> {
    rows.into_iter().filter(|r| matches_filter(r.record, text)).collect()
}

/// The `n` highest `ok` values, descending, ties by key ascending.
pub fn top_n(items: impl IntoIterator<Item = (ProcKey, Value<f64>)>, n: usize) -> Vec<(ProcKey, f64)> {
    let mut ranked: Vec<(ProcKey, f64)> = items
        .into_iter()
        .filter_map(|(k, v)| v.get().filter(|x| x.is_finite()).map(|x| (k, x)))
        .collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(n);
    ranked
}

/// Parent/child structure over a slice of rows (indices into that slice).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tree {
    pub parent: Vec<Option<usize>>,
    /// Children in input order (sort the rows first for sorted siblings).
    pub children: Vec<Vec<usize>>,
    /// Roots in input order.
    pub roots: Vec<usize>,
}

impl Tree {
    /// Builds the tree. A parent link is kept only if the parent row exists, its start time ≤ the
    /// child's, and the link creates no cycle; otherwise the row is a root.
    pub fn build(records: &[&ProcessRecord]) -> Tree {
        let n = records.len();
        let mut by_pid: HashMap<u32, usize> = HashMap::with_capacity(n);
        for (i, r) in records.iter().enumerate() {
            // first row with a pid wins (live rows come before exited ones)
            by_pid.entry(r.pid).or_insert(i);
        }
        let mut parent: Vec<Option<usize>> = records
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let p = *by_pid.get(&r.ppid.shown()?)?;
                (p != i && records[p].start_time <= r.start_time).then_some(p)
            })
            .collect();
        // detach links that close a cycle
        for i in 0..n {
            let mut cur = parent[i];
            let mut steps = 0;
            while let Some(p) = cur {
                if p == i || steps > n {
                    parent[i] = None;
                    break;
                }
                cur = parent[p];
                steps += 1;
            }
        }
        let mut children = vec![Vec::new(); n];
        let mut roots = Vec::new();
        for (i, p) in parent.iter().enumerate() {
            match p {
                Some(p) => children[*p].push(i),
                None => roots.push(i),
            }
        }
        Tree {
            parent,
            children,
            roots,
        }
    }

    pub fn from_rows(rows: &[ProcRow<'_>]) -> Tree {
        let records: Vec<&ProcessRecord> = rows.iter().map(|r| r.record).collect();
        Tree::build(&records)
    }

    /// Depth-first order as `(index, depth)`; children of collapsed rows are skipped.
    pub fn flatten(&self, is_collapsed: impl Fn(usize) -> bool) -> Vec<(usize, usize)> {
        let mut out = Vec::with_capacity(self.parent.len());
        let mut stack: Vec<(usize, usize)> = self.roots.iter().rev().map(|&r| (r, 0)).collect();
        while let Some((i, depth)) = stack.pop() {
            out.push((i, depth));
            if !is_collapsed(i) {
                stack.extend(self.children[i].iter().rev().map(|&c| (c, depth + 1)));
            }
        }
        out
    }

    /// All descendants of `i` (for tree actions), depth-first.
    pub fn descendants(&self, i: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut stack: Vec<usize> = self.children[i].iter().rev().copied().collect();
        while let Some(c) = stack.pop() {
            out.push(c);
            stack.extend(self.children[c].iter().rev());
        }
        out
    }
}

/// Rank glow tracker (`highlightProcessUpdates`).
///
/// an occasional accent. A row glows when it enters the top window, or when it climbs at
/// least [`RANK_GLOW_CLIMB`] ranks and still holds that rank on the next sample; ordinary
/// reshuffles never glow. A row glows at most once per [`RANK_GLOW_COOLDOWN_NS`]. The first ranking
/// fed only seeds the ranks.
#[derive(Clone, Debug, Default)]
pub struct RankGlow {
    seeded: bool,
    ranks: HashMap<ProcKey, usize>,
    /// rows that climbed last sample: the rank they climbed from
    climbing: HashMap<ProcKey, usize>,
    started: HashMap<ProcKey, u64>,
}

impl RankGlow {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds the current ranking (rows in display order) of one sample.
    pub fn update(&mut self, ranked: &[ProcKey], now_ns: u64) {
        let mut ranks = HashMap::with_capacity(RANK_GLOW_TOP);
        let mut climbing = HashMap::new();
        for (rank, key) in ranked.iter().take(RANK_GLOW_TOP).enumerate() {
            ranks.insert(*key, rank);
            if !self.seeded {
                continue;
            }
            let fire = match (self.ranks.get(key), self.climbing.get(key)) {
                // entered the top window
                (None, _) => true,
                // climbed last sample and still holds it
                (_, Some(&from)) if rank + RANK_GLOW_CLIMB <= from => true,
                (Some(&prev), _) => {
                    if rank + RANK_GLOW_CLIMB <= prev {
                        climbing.insert(*key, prev);
                    }
                    false
                }
            };
            if fire {
                self.start(*key, now_ns);
            }
        }
        self.seeded = true;
        self.ranks = ranks;
        self.climbing = climbing;
        self.started
            .retain(|_, t| now_ns.saturating_sub(*t) < RANK_GLOW_COOLDOWN_NS);
    }

    fn start(&mut self, key: ProcKey, now_ns: u64) {
        let cooling = self
            .started
            .get(&key)
            .is_some_and(|t| now_ns.saturating_sub(*t) < RANK_GLOW_COOLDOWN_NS);
        if !cooling {
            self.started.insert(key, now_ns);
        }
    }

    /// Tint alpha: [`RANK_GLOW_ALPHA`] easing out to 0 over [`RANK_GLOW_DURATION_NS`].
    pub fn alpha(&self, key: &ProcKey, now_ns: u64) -> f64 {
        self.started
            .get(key)
            .map_or(0.0, |t| glow_alpha(now_ns.saturating_sub(*t)))
    }

    /// Whether a row still in the top window is fading at `now_ns` (the loop keeps redrawing while
    /// one is); rows that dropped out or exited are not drawn, so they do not count.
    pub fn active(&self, now_ns: u64) -> bool {
        self.started
            .iter()
            .any(|(k, t)| self.ranks.contains_key(k) && glow_alpha(now_ns.saturating_sub(*t)) > 0.0)
    }

    /// Forgets the ranking (e.g. after a sort or filter change): the next one only seeds. Cooldowns
    /// are kept.
    pub fn reseed(&mut self) {
        self.seeded = false;
        self.ranks.clear();
        self.climbing.clear();
    }
}

// quadratic ease-out, so the tint fades smoothly per redraw
fn glow_alpha(elapsed_ns: u64) -> f64 {
    let left = fade(1.0, elapsed_ns, RANK_GLOW_DURATION_NS);
    RANK_GLOW_ALPHA * left * left
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::derive::ProcMetrics;

    fn rec(pid: u32, ppid: Option<u32>, start: u64, name: &str, mem: Value<u64>) -> ProcessRecord {
        ProcessRecord {
            pid,
            ppid: ppid.map_or_else(Value::unavailable, Value::ok),
            start_time: start,
            name: Value::ok(name.to_string()),
            user: Value::ok("alice".to_string()),
            mem,
            ..ProcessRecord::default()
        }
    }

    fn metrics(r: &ProcessRecord, cpu: Value<f64>) -> ProcMetrics {
        ProcMetrics {
            key: ProcKey::of(r),
            cpu: cpu.clone(),
            cpu_smoothed: cpu,
            ..ProcMetrics::empty(ProcKey::of(r))
        }
    }

    #[test]
    fn key_order_pid_then_start() {
        let a = ProcKey { pid: 1, start_time: 9 };
        let b = ProcKey { pid: 2, start_time: 0 };
        let c = ProcKey { pid: 2, start_time: 1 };
        assert!(a < b && b < c);
    }

    #[test]
    fn non_ok_sorts_last_both_directions() {
        let recs = [
            rec(1, None, 0, "a", Value::ok(100)),
            rec(2, None, 0, "b", Value::access_denied()),
            rec(3, None, 0, "c", Value::ok(300)),
            rec(4, None, 0, "d", Value::ok(100)),
        ];
        let ms: Vec<ProcMetrics> = recs.iter().map(|r| metrics(r, Value::no_baseline())).collect();
        let mut rows: Vec<ProcRow> = recs
            .iter()
            .zip(&ms)
            .map(|(record, metrics)| ProcRow {
                record,
                metrics,
                exited_at_ns: None,
            })
            .collect();
        let pids = |rows: &[ProcRow]| rows.iter().map(|r| r.record.pid).collect::<Vec<_>>();

        sort_rows(&mut rows, Sort::default(), true);
        assert_eq!(pids(&rows), vec![3, 1, 4, 2]);
        sort_rows(
            &mut rows,
            Sort {
                column: SortColumn::Memory,
                direction: SortDirection::Ascending,
            },
            true,
        );
        assert_eq!(pids(&rows), vec![1, 4, 3, 2]);
        // all cpu non-ok → ties by pid
        sort_rows(
            &mut rows,
            Sort {
                column: SortColumn::Cpu,
                direction: SortDirection::Descending,
            },
            true,
        );
        assert_eq!(pids(&rows), vec![1, 2, 3, 4]);
    }

    #[test]
    fn stale_values_sort_by_value() {
        let recs = [
            rec(1, None, 0, "a", Value::stale(500)),
            rec(2, None, 0, "b", Value::ok(100)),
            rec(3, None, 0, "c", Value::unavailable()),
        ];
        let cpus = [Value::stale(9.0), Value::ok(1.0), Value::no_baseline()];
        let ms: Vec<ProcMetrics> = recs.iter().zip(cpus).map(|(r, c)| metrics(r, c)).collect();
        let mut rows: Vec<ProcRow> = recs
            .iter()
            .zip(&ms)
            .map(|(record, metrics)| ProcRow {
                record,
                metrics,
                exited_at_ns: None,
            })
            .collect();
        let pids = |rows: &[ProcRow]| rows.iter().map(|r| r.record.pid).collect::<Vec<_>>();
        sort_rows(&mut rows, Sort::default(), true);
        assert_eq!(pids(&rows), vec![1, 2, 3]);
        sort_rows(
            &mut rows,
            Sort {
                column: SortColumn::Cpu,
                direction: SortDirection::Ascending,
            },
            true,
        );
        assert_eq!(pids(&rows), vec![2, 1, 3]);
    }

    #[test]
    fn sorts_text_case_insensitively() {
        let recs = [
            rec(1, None, 0, "beta", Value::ok(0)),
            rec(2, None, 0, "Alpha", Value::ok(0)),
        ];
        let ms: Vec<ProcMetrics> = recs.iter().map(|r| metrics(r, Value::ok(0.0))).collect();
        let mut rows: Vec<ProcRow> = recs
            .iter()
            .zip(&ms)
            .map(|(record, metrics)| ProcRow {
                record,
                metrics,
                exited_at_ns: None,
            })
            .collect();
        sort_rows(
            &mut rows,
            Sort {
                column: SortColumn::Name,
                direction: SortDirection::Ascending,
            },
            false,
        );
        assert_eq!(rows[0].record.pid, 2);
    }

    #[test]
    fn filter_by_name_user_pid() {
        let r = rec(4321, None, 0, "Safari", Value::ok(0));
        assert!(matches_filter(&r, "saf"));
        assert!(matches_filter(&r, "ALICE"));
        assert!(matches_filter(&r, "432"));
        assert!(matches_filter(&r, "  "));
        assert!(!matches_filter(&r, "chrome"));
    }

    #[test]
    fn top_n_ok_only_desc_ties_by_pid() {
        let k = |pid| ProcKey { pid, start_time: 0 };
        let items = vec![
            (k(5), Value::ok(10.0)),
            (k(2), Value::ok(10.0)),
            (k(3), Value::no_baseline()),
            (k(4), Value::ok(50.0)),
            (k(1), Value::ok(1.0)),
        ];
        let top = top_n(items.clone(), 3);
        assert_eq!(top, vec![(k(4), 50.0), (k(2), 10.0), (k(5), 10.0)]);
        assert_eq!(top_n(items, TOP_N).len(), 4);
    }

    #[test]
    fn tree_rules() {
        let recs = [
            rec(1, Some(0), 10, "launchd", Value::ok(0)),
            rec(2, Some(1), 20, "child", Value::ok(0)),
            rec(3, Some(2), 30, "grandchild", Value::ok(0)),
            // parent started after the child → detached
            rec(4, Some(5), 10, "orphan", Value::ok(0)),
            rec(5, Some(1), 50, "late", Value::ok(0)),
            // cycle 6 ↔ 7
            rec(6, Some(7), 60, "x", Value::ok(0)),
            rec(7, Some(6), 60, "y", Value::ok(0)),
            // missing parent
            rec(8, Some(99), 1, "z", Value::ok(0)),
        ];
        let refs: Vec<&ProcessRecord> = recs.iter().collect();
        let t = Tree::build(&refs);
        assert_eq!(t.parent[1], Some(0));
        assert_eq!(t.parent[2], Some(1));
        assert_eq!(t.parent[3], None);
        assert_eq!(t.parent[4], Some(0));
        assert!(t.parent[5].is_none() || t.parent[6].is_none());
        assert_eq!(t.parent[7], None);
        assert_eq!(t.descendants(0), vec![1, 2, 4]);
        let flat = t.flatten(|_| false);
        assert_eq!(&flat[..4], &[(0, 0), (1, 1), (2, 2), (4, 1)]);
        let collapsed = t.flatten(|i| i == 0);
        assert_eq!(collapsed[0], (0, 0));
        assert!(!collapsed.iter().any(|&(i, _)| i == 1));
    }

    fn k(pid: u32) -> ProcKey {
        ProcKey { pid, start_time: 0 }
    }

    const S: u64 = 1_000_000_000;

    // feeds one ranking per second; returns which pids start glowing at each sample
    fn script(g: &mut RankGlow, samples: &[&[u32]]) -> Vec<Vec<u32>> {
        samples
            .iter()
            .enumerate()
            .map(|(i, ranked)| {
                let now = i as u64 * S;
                let keys: Vec<ProcKey> = ranked.iter().map(|&p| k(p)).collect();
                g.update(&keys, now);
                let mut lit: Vec<u32> = ranked
                    .iter()
                    .copied()
                    .filter(|&p| (g.alpha(&k(p), now) - RANK_GLOW_ALPHA).abs() < 1e-12)
                    .collect();
                lit.sort_unstable();
                lit
            })
            .collect()
    }

    #[test]
    fn rank_glow_fades() {
        let mut g = RankGlow::new();
        g.update(&[k(1), k(2)], 0);
        // the first ranking only seeds
        assert_eq!(g.alpha(&k(1), 0), 0.0);
        g.update(&[k(1), k(2), k(3)], S);
        assert_eq!(g.alpha(&k(3), S), RANK_GLOW_ALPHA);
        // eases out: a quarter of the peak at half time, monotonically down, gone at the end
        let half = g.alpha(&k(3), S + RANK_GLOW_DURATION_NS / 2);
        assert!((half - RANK_GLOW_ALPHA / 4.0).abs() < 1e-9);
        let mut last = RANK_GLOW_ALPHA;
        for ms in (0..=1500).step_by(50) {
            let a = g.alpha(&k(3), S + ms * 1_000_000);
            assert!(a <= last);
            last = a;
        }
        assert_eq!(g.alpha(&k(3), S + RANK_GLOW_DURATION_NS), 0.0);
        assert!(g.active(S + RANK_GLOW_DURATION_NS - 1));
        assert!(!g.active(S + RANK_GLOW_DURATION_NS));
    }

    #[test]
    fn rank_glow_ignores_reshuffles() {
        let mut g = RankGlow::new();
        let lit = script(
            &mut g,
            &[
                &[1, 2, 3, 4, 5],
                &[2, 1, 4, 3, 5],
                &[1, 3, 2, 5, 4],
                // 5 climbs 2 ranks: not enough
                &[1, 5, 3, 2, 4],
                &[3, 1, 5, 4, 2],
            ],
        );
        assert!(lit.iter().all(Vec::is_empty), "{lit:?}");
    }

    #[test]
    fn rank_glow_on_entry_and_held_climb() {
        let mut g = RankGlow::new();
        let lit = script(
            &mut g,
            &[
                &[1, 2, 3, 4, 5, 6],
                // 9 enters the top list
                &[1, 2, 3, 4, 5, 9],
                // 9 climbs 4 ranks and holds it next sample, but the 10 s cooldown from its entry glow
                // one sample earlier suppresses a second glow
                &[1, 9, 2, 3, 4, 5],
                &[1, 9, 2, 3, 4, 5],
                // 5 climbs 3 but falls back on the next sample: never glows
                &[1, 9, 5, 2, 3, 4],
                &[1, 9, 2, 3, 4, 5],
            ],
        );
        assert_eq!(lit, vec![vec![], vec![9], vec![], vec![], vec![], vec![]]);
    }

    #[test]
    fn rank_glow_climb_held() {
        let mut g = RankGlow::new();
        let mut samples: Vec<&[u32]> = vec![&[1, 2, 3, 4, 5, 6]];
        // 6 climbs to the top at t = 1 s and holds at t = 2 s
        samples.push(&[6, 1, 2, 3, 4, 5]);
        samples.push(&[6, 1, 2, 3, 4, 5]);
        let lit = script(&mut g, &samples);
        assert_eq!(lit, vec![vec![], vec![], vec![6]]);
    }

    #[test]
    fn rank_glow_active_only_for_listed_rows() {
        let mut g = RankGlow::new();
        g.update(&[k(1), k(2)], 0);
        g.update(&[k(1), k(2), k(3)], S);
        assert!(g.active(S + 1));
        // 3 drops out (or exits) while still fading: nothing drawn, nothing keeps the loop awake
        g.update(&[k(1), k(2)], S + 100_000_000);
        assert!(g.alpha(&k(3), S + 100_000_000) > 0.0);
        assert!(!g.active(S + 100_000_000));
    }

    #[test]
    fn rank_glow_reseed_only_seeds() {
        let mut g = RankGlow::new();
        g.update(&[k(1), k(2), k(3)], 0);
        g.reseed();
        // a wholly different ranking after a sort change: nothing enters
        g.update(&[k(7), k(8), k(9)], S);
        assert!(!g.active(S));
        // the ranking after that is compared as usual
        g.update(&[k(7), k(8), k(4)], 2 * S);
        assert_eq!(g.alpha(&k(4), 2 * S), RANK_GLOW_ALPHA);
    }

    #[test]
    fn rank_glow_once_per_cooldown() {
        let mut g = RankGlow::new();
        let a: &[u32] = &[1, 2, 3];
        let b: &[u32] = &[1, 2, 7];
        // 7 and 3 take turns dropping out and re-entering every second
        let samples: Vec<&[u32]> = (0..14).map(|i| if i % 2 == 0 { a } else { b }).collect();
        let lit = script(&mut g, &samples);
        let starts = |pid: u32| -> Vec<usize> { (0..lit.len()).filter(|&i| lit[i].contains(&pid)).collect() };
        assert_eq!(starts(7), vec![1, 11]);
        assert_eq!(starts(3), vec![2, 12]);
        assert!(starts(1).is_empty() && starts(2).is_empty());
    }
}
