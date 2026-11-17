//! Disks and volumes.

use std::collections::HashMap;
use std::ffi::CString;
use std::path::{Path, PathBuf};

use insider_core::raw::{DiskKind, DiskRecord, VolumeRecord};
use insider_core::value::Value;

use super::procfs::{attr, attr_u64, read_capped};

const SYS_BLOCK: &str = "/sys/class/block";
const MAX_DISKSTATS: u64 = 8 << 20;
const MAX_MOUNTINFO: u64 = 8 << 20;
const MAX_DEVICES: usize = 65_535;
const SECTOR: u64 = 512;
const MS_NS: u64 = 1_000_000;

const SKIP_PREFIXES: [&str; 5] = ["loop", "ram", "fd", "sr", "zram"];
/// pseudo filesystems.
const SKIP_FS: [&str; 15] = [
    "rootfs",
    "devtmpfs",
    "squashfs",
    "overlay",
    "cgroup2",
    "devpts",
    "ramfs",
    "autofs",
    "fuse.portal",
    "fuse.gvfsd-fuse",
    "efivarfs",
    "tracefs",
    "tmpfs",
    "proc",
    "sysfs",
];
const SKIP_MOUNT_DIRS: [&str; 3] = ["/dev", "/var/run", "/var/lock"];

/// One `/proc/diskstats` row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiskStats {
    pub reads: u64,
    pub read_sectors: u64,
    pub read_ms: u64,
    pub writes: u64,
    pub write_sectors: u64,
    pub write_ms: u64,
    pub io_ticks_ms: u64,
}

/// Rows by device name; lines with < 14 tokens ignored.
pub fn parse_diskstats(text: &str) -> HashMap<String, DiskStats> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let t: Vec<&str> = line.split_whitespace().collect();
        if t.len() < 14 {
            continue;
        }
        let n = |i: usize| t[i].parse::<u64>().unwrap_or(0);
        out.insert(
            t[2].to_string(),
            DiskStats {
                reads: n(3),
                read_sectors: n(5),
                read_ms: n(6),
                writes: n(7),
                write_sectors: n(9),
                write_ms: n(10),
                io_ticks_ms: n(12),
            },
        );
    }
    out
}

/// One `/proc/self/mountinfo` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub major: u32,
    pub minor: u32,
    pub mount_point: String,
    pub fs: String,
    pub source: String,
}

/// `\ooo` octal escapes (`\040` space, `\011` tab, `\012` newline, `\134` backslash).
pub fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 4 <= b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            let v = b[i + 1..i + 4].iter().fold(0u32, |a, c| a * 8 + u32::from(c - b'0'));
            if let Ok(byte) = u8::try_from(v) {
                out.push(byte);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_mountinfo(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let (pre, post) = line.split_once(" - ")?;
            let pre: Vec<&str> = pre.split(' ').collect();
            let mut post = post.split(' ');
            let (maj, min) = pre.get(2)?.split_once(':')?;
            Some(Mount {
                major: maj.parse().ok()?,
                minor: min.parse().ok()?,
                mount_point: unescape(pre.get(4)?),
                fs: unescape(post.next()?),
                source: unescape(post.next().unwrap_or("")),
            })
        })
        .collect()
}

pub fn skip_mount(m: &Mount) -> bool {
    let under = |dir: &str| {
        m.mount_point == dir
            || m.mount_point
                .strip_prefix(dir)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    SKIP_MOUNT_DIRS.iter().any(|d| under(d)) || m.source == "rootfs" || SKIP_FS.contains(&m.fs.as_str())
}

/// The visible root: the last `/` entry in mountinfo order (top of the stack, e.g. over an initramfs `rootfs`).
pub fn root_mount(mounts: &[Mount]) -> Option<&Mount> {
    mounts.iter().rfind(|m| m.mount_point == "/")
}

/// Mounts to report: the visible root whatever its type (boot volume = `/`), the rest by the skip list.
pub fn volume_mounts(mounts: &[Mount]) -> Vec<&Mount> {
    let root = root_mount(mounts);
    mounts
        .iter()
        .filter(|m| {
            if m.mount_point == "/" {
                root.is_some_and(|r| std::ptr::eq(*m, r))
            } else {
                !skip_mount(m)
            }
        })
        .collect()
}

/// Last component of the mount point, `/` for root.
pub fn volume_name(mount_point: &str) -> String {
    mount_point
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("/")
        .to_string()
}

pub fn skip_name(name: &str) -> bool {
    SKIP_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// Capacity in bytes from sysfs `size` (512-byte sectors); `None` when the device has no medium.
// no medium (size 0 or unreadable), e.g. disconnected nbd or empty card reader
pub fn medium_bytes(size_sectors: Option<u64>) -> Option<u64> {
    size_sectors.filter(|&s| s > 0).map(|s| s.saturating_mul(SECTOR))
}

/// `<name>:path:<weakly-canonical sysfs path>`.
fn disk_id(name: &str) -> String {
    let p = Path::new(SYS_BLOCK).join(name);
    let canon = std::fs::canonicalize(&p).unwrap_or(p);
    format!("{name}:path:{}", canon.display())
}

/// Whole-disk names from sysfs.
fn block_names() -> Result<Vec<String>, String> {
    let dir = std::fs::read_dir(SYS_BLOCK).map_err(|_| "sysfs block-device enumeration failed".to_string())?;
    let mut out = Vec::new();
    for entry in dir {
        let entry = entry.map_err(|_| "sysfs block-device iteration failed".to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if skip_name(&name) || entry.path().join("partition").exists() {
            continue;
        }
        if out.len() >= MAX_DEVICES {
            return Err("Block-device count exceeded safety limit".to_string());
        }
        out.push(name);
    }
    out.sort();
    Ok(out)
}

/// Block name behind `major:minor`, a partition mapped to its parent disk.
fn owning_disk(major: u32, minor: u32) -> Option<String> {
    let dev = std::fs::canonicalize(format!("/dev/block/{major}:{minor}")).ok()?;
    let name = dev.file_name()?.to_string_lossy().into_owned();
    let sys = Path::new(SYS_BLOCK).join(&name);
    if !sys.join("partition").exists() {
        return Some(name);
    }
    let canon: PathBuf = std::fs::canonicalize(&sys).ok()?;
    Some(canon.parent()?.file_name()?.to_string_lossy().into_owned())
}

fn read_mounts() -> Option<Vec<Mount>> {
    read_capped("/proc/self/mountinfo", MAX_MOUNTINFO)
        .ok()
        .map(|t| parse_mountinfo(&t))
}

/// `(free, capacity)` bytes from `statvfs(3)`.
fn statvfs(path: &str) -> Option<(u64, u64)> {
    let c = CString::new(path).ok()?;
    // SAFETY: zeroed statvfs is a valid out buffer.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a NUL-terminated path and `st` a valid out pointer.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    let (bavail, blocks, frsize) = (st.f_bavail as u64, st.f_blocks as u64, st.f_frsize as u64);
    Some((bavail.saturating_mul(frsize), blocks.saturating_mul(frsize)))
}

pub struct DiskCollector {}

impl DiskCollector {
    pub fn new() -> Self {
        DiskCollector {}
    }

    pub fn disks(&mut self) -> Result<Vec<DiskRecord>, String> {
        let names = block_names()?;
        let text = read_capped("/proc/diskstats", MAX_DISKSTATS)
            .map_err(|_| "procfs disk statistics unavailable".to_string())?;
        let stats = parse_diskstats(&text);
        let root = read_mounts().map(|ms| root_mount(&ms).and_then(|m| owning_disk(m.major, m.minor)));
        let mut out = Vec::new();
        for name in names {
            let Some(s) = stats.get(&name) else {
                continue;
            };
            let sys = Path::new(SYS_BLOCK).join(&name);
            let Some(capacity) = medium_bytes(attr_u64(sys.join("size"))) else {
                continue;
            };
            let kind = match attr_u64(sys.join("queue/rotational")) {
                Some(1) => Value::ok(DiskKind::Hdd),
                Some(0) => Value::ok(DiskKind::Ssd),
                _ => Value::unavailable(),
            };
            out.push(DiskRecord {
                id: disk_id(&name),
                model: attr(sys.join("device/model")).map_or_else(Value::unavailable, Value::ok),
                capacity: Value::ok(capacity),
                kind,
                system: root
                    .as_ref()
                    .map_or_else(Value::unavailable, |r| Value::ok(r.as_deref() == Some(name.as_str()))),
                logical_block: attr_u64(sys.join("queue/logical_block_size"))
                    .map_or_else(Value::unavailable, Value::ok),
                read_bytes: Value::ok(s.read_sectors.saturating_mul(SECTOR)),
                write_bytes: Value::ok(s.write_sectors.saturating_mul(SECTOR)),
                reads: Value::ok(s.reads),
                writes: Value::ok(s.writes),
                read_time_ns: Value::ok(s.read_ms.saturating_mul(MS_NS)),
                write_time_ns: Value::ok(s.write_ms.saturating_mul(MS_NS)),
                busy_time_ns: Value::ok(s.io_ticks_ms.saturating_mul(MS_NS)),
                name: Value::ok(name),
                ..Default::default()
            });
        }
        Ok(out)
    }

    pub fn volumes(&mut self) -> Result<Vec<VolumeRecord>, String> {
        let mounts = read_mounts().ok_or_else(|| "mountinfo unavailable".to_string())?;
        let disks = block_names().unwrap_or_default();
        let mut out = Vec::new();
        for m in volume_mounts(&mounts) {
            let Some((free, capacity)) = statvfs(&m.mount_point) else {
                continue;
            };
            if capacity == 0 {
                continue;
            }
            let disk_id = match owning_disk(m.major, m.minor) {
                Some(d) if disks.contains(&d) => Value::ok(disk_id(&d)),
                _ if m.major == 0 => Value::not_applicable(),
                _ => Value::unavailable(),
            };
            out.push(VolumeRecord {
                id: m.mount_point.clone(),
                name: Value::ok(volume_name(&m.mount_point)),
                mount: Value::ok(m.mount_point.clone()),
                fs: Value::ok(m.fs.clone()),
                disk_id,
                capacity: Value::ok(capacity),
                free: Value::ok(free),
                used: Value::ok(capacity.saturating_sub(free)),
                boot: m.mount_point == "/",
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diskstats() {
        let t = "   8       0 sda 100 2 300 40 50 6 700 80 3 120 135 0 0 0 0\n\
                 7 0 loop0 1 2 3\n\
                 259 0 nvme0n1 1 0 8 2 3 0 16 4 0 5 6 0 0 0 0 0 0\n";
        let m = parse_diskstats(t);
        assert_eq!(m.len(), 2);
        let s = m["sda"];
        assert_eq!((s.reads, s.read_sectors, s.read_ms), (100, 300, 40));
        assert_eq!((s.writes, s.write_sectors, s.write_ms), (50, 700, 80));
        assert_eq!(s.io_ticks_ms, 120);
        assert_eq!(m["nvme0n1"].write_sectors, 16);
    }

    #[test]
    fn mountinfo() {
        let t = "22 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw\n\
                 30 22 8:1 / /mnt/my\\040disk rw - vfat /dev/sda1 rw\n\
                 40 22 0:5 / /dev rw - devtmpfs udev rw\n\
                 41 22 0:44 / /run/user/1000 rw - tmpfs tmpfs rw\n\
                 bad line\n";
        let m = parse_mountinfo(t);
        assert_eq!(m.len(), 4);
        assert_eq!((m[0].major, m[0].minor), (259, 2));
        assert_eq!(m[0].fs, "ext4");
        assert_eq!(m[0].source, "/dev/nvme0n1p2");
        assert_eq!(m[1].mount_point, "/mnt/my disk");
        assert!(!skip_mount(&m[0]));
        assert!(!skip_mount(&m[1]));
        assert!(skip_mount(&m[2]));
        assert!(skip_mount(&m[3]));
    }

    #[test]
    fn skips() {
        let mk = |mp: &str, fs: &str, src: &str| Mount {
            major: 0,
            minor: 1,
            mount_point: mp.into(),
            fs: fs.into(),
            source: src.into(),
        };
        assert!(skip_mount(&mk("/dev/shm", "ext4", "x")));
        assert!(skip_mount(&mk("/var/lock", "ext4", "x")));
        assert!(!skip_mount(&mk("/devices", "ext4", "x")));
        assert!(skip_mount(&mk("/", "ext4", "rootfs")));
        assert!(skip_mount(&mk("/", "overlay", "overlay")));
        assert!(skip_mount(&mk("/var/lib/docker/x", "overlay", "overlay")));
        assert!(skip_mount(&mk("/mnt/rootfs", "ext4", "rootfs")));
        assert!(skip_mount(&mk("/snap/x", "squashfs", "x")));
        assert!(!skip_mount(&mk("/net", "nfs4", "host:/export")));
        assert!(!skip_mount(&mk("/ssh", "fuse.sshfs", "u@h:")));
    }

    fn mount(mp: &str, fs: &str, src: &str) -> Mount {
        Mount {
            major: 0,
            minor: 1,
            mount_point: mp.into(),
            fs: fs.into(),
            source: src.into(),
        }
    }

    #[test]
    fn stacked_root() {
        let ms = vec![mount("/", "rootfs", "rootfs"), mount("/", "ext4", "/dev/sda1")];
        let v = volume_mounts(&ms);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].fs, "ext4");
        assert_eq!(root_mount(&ms).map(|m| m.fs.as_str()), Some("ext4"));
    }

    #[test]
    fn overlay_root() {
        let ms = vec![
            mount("/", "overlay", "overlay"),
            mount("/var/lib/docker/x", "overlay", "overlay"),
            mount("/home", "ext4", "/dev/sda2"),
            mount("/mnt/rootfs", "ext4", "rootfs"),
        ];
        let v: Vec<&str> = volume_mounts(&ms).iter().map(|m| m.mount_point.as_str()).collect();
        assert_eq!(v, ["/", "/home"]);
        assert!(volume_mounts(&[]).is_empty());
    }

    #[test]
    fn unescapes() {
        assert_eq!(unescape("a\\040b\\011c\\134d"), "a b\tc\\d");
        assert_eq!(unescape("x\\04"), "x\\04");
        assert_eq!(unescape("x\\999"), "x\\999");
        assert_eq!(unescape("plain"), "plain");
    }

    #[test]
    fn names() {
        assert_eq!(volume_name("/"), "/");
        assert_eq!(volume_name("/home"), "home");
        assert_eq!(volume_name("/mnt/data/"), "data");
        assert!(skip_name("loop3"));
        assert!(skip_name("zram0"));
        assert!(skip_name("sr0"));
        assert!(!skip_name("sda"));
        assert!(!skip_name("dm-0"));
    }

    #[test]
    fn medium() {
        assert_eq!(medium_bytes(Some(0)), None);
        assert_eq!(medium_bytes(None), None);
        assert_eq!(medium_bytes(Some(2)), Some(1024));
        assert_eq!(medium_bytes(Some(u64::MAX)), Some(u64::MAX));
    }
}
