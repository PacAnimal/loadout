//! Block-storage statistics, disk metadata and mounted volumes.
//!

use std::collections::HashMap;
use std::time::{Duration, Instant};

use insider_core::raw::{DiskKind, DiskRecord, VolumeRecord};
use insider_core::value::{State, Value};

use super::iokit::{self, IoObject, SERVICE_PLANE, as_bool, as_dict, as_i64, as_string, dict_get};
use super::sys::c_chars_to_string;
use crate::unix::{errno, errno_state};

/// Whole-disk BSD name of a device node or partition: `/dev/disk3s1s1` → `disk3`.
pub fn whole_disk(dev: &str) -> Option<String> {
    let name = dev.strip_prefix("/dev/").unwrap_or(dev);
    let name = name.strip_prefix('r').filter(|n| n.starts_with("disk")).unwrap_or(name);
    let digits = name.strip_prefix("disk")?;
    let n: String = digits.chars().take_while(char::is_ascii_digit).collect();
    (!n.is_empty()).then(|| format!("disk{n}"))
}

/// `Medium Type` text → kind.
pub fn medium_kind(medium: &str) -> DiskKind {
    match medium {
        "Solid State" => DiskKind::Ssd,
        "Rotational" => DiskKind::Hdd,
        _ => DiskKind::Unknown,
    }
}

fn counter(stats: &Option<core_foundation::dictionary::CFDictionary>, key: &str) -> Value<u64> {
    match stats {
        None => Value::unavailable(),
        Some(d) => dict_get(d, key)
            .and_then(|v| as_i64(&v))
            .and_then(|v| u64::try_from(v).ok())
            .map_or_else(Value::unavailable, Value::ok),
    }
}

/// Device → physical disk map is device metadata.
const PHYS_TTL: Duration = Duration::from_secs(60);
const MAX_DEPTH: usize = 32;

/// BSD name of a device node: `/dev/disk3s1s1` → `disk3s1s1`.
pub fn bsd_name(dev: &str) -> Option<&str> {
    let name = dev.strip_prefix("/dev/")?;
    name.starts_with("disk").then_some(name)
}

/// Resolves volume devices to the physical whole disk behind them.
pub struct DiskCollector {
    phys: HashMap<String, Option<String>>,
    phys_at: Instant,
    fs_buf: Vec<libc::statfs>,
}

impl DiskCollector {
    pub fn new() -> Self {
        DiskCollector {
            phys: HashMap::new(),
            phys_at: Instant::now(),
            fs_buf: Vec::new(),
        }
    }

    fn expire(&mut self) {
        if self.phys_at.elapsed() >= PHYS_TTL {
            self.phys.clear();
            self.phys_at = Instant::now();
        }
    }

    /// Physical whole disk behind `bsd`: an APFS volume (`disk3s1s1`) resolves through its container
    /// and physical store (`disk0s2`) to `disk0`.
    fn physical(&mut self, bsd: &str) -> Option<String> {
        if let Some(v) = self.phys.get(bsd) {
            return v.clone();
        }
        let v = physical_disk(bsd);
        self.phys.insert(bsd.to_string(), v.clone());
        v
    }

    pub fn disks(&mut self) -> Result<Vec<DiskRecord>, String> {
        self.expire();
        let root = root_device().and_then(|dev| {
            let bsd = bsd_name(&dev).ok_or(State::Unavailable)?;
            self.physical(bsd).or_else(|| whole_disk(bsd)).ok_or(State::Unavailable)
        });
        read_disks(root)
    }

    pub fn volumes(&mut self) -> Result<Vec<VolumeRecord>, String> {
        self.expire();
        let mut buf = std::mem::take(&mut self.fs_buf);
        let r = read_volumes(&mut buf, |dev| {
            bsd_name(dev).and_then(|b| self.physical(b).or_else(|| whole_disk(b)))
        });
        self.fs_buf = buf;
        r
    }
}

/// Walks up the service plane from the IOMedia of `bsd` to the first block-storage driver; the last
/// whole media passed on the way is the physical disk.
fn physical_disk(bsd: &str) -> Option<String> {
    let mut cur = iokit::media_for_bsd(bsd)?;
    let mut whole: Option<String> = None;
    for _ in 0..MAX_DEPTH {
        if cur.conforms_to(c"IOBlockStorageDriver") {
            return whole;
        }
        if cur.conforms_to(c"IOMedia") && cur.property("Whole").and_then(|v| as_bool(&v)) == Some(true) {
            whole = cur.property("BSD Name").and_then(|v| as_string(&v));
        }
        cur = cur.parent(SERVICE_PLANE)?;
    }
    None
}

fn read_disks(root: Result<String, State>) -> Result<Vec<DiskRecord>, String> {
    let iter = iokit::matching_services(c"IOBlockStorageDriver").ok_or("IOServiceGetMatchingServices failed")?;
    let mut out = Vec::new();
    for driver in iter {
        let Some(media) = whole_media(&driver) else {
            continue;
        };
        let Some(bsd) = media.property("BSD Name").and_then(|v| as_string(&v)) else {
            continue;
        };
        // disk images sit under the IOHDIX driver stack
        if is_disk_image(&driver) {
            continue;
        }
        let stats = driver.property("Statistics").and_then(as_dict);
        let device = driver.parent(SERVICE_PLANE);
        let chars = device
            .as_ref()
            .and_then(|d| d.property("Device Characteristics"))
            .and_then(as_dict);
        let text = |key: &str| match &chars {
            Some(d) => dict_get(d, key)
                .and_then(|v| as_string(&v))
                .filter(|s| !s.is_empty())
                .map_or_else(Value::unavailable, Value::ok),
            None => Value::unavailable(),
        };
        let protocol = device
            .as_ref()
            .and_then(|d| d.property("Protocol Characteristics"))
            .and_then(as_dict)
            .and_then(|d| dict_get(&d, "Physical Interconnect"))
            .and_then(|v| as_string(&v));
        let kind = match &chars {
            Some(d) => dict_get(d, "Medium Type")
                .and_then(|v| as_string(&v))
                .map_or_else(Value::unavailable, |m| Value::ok(medium_kind(&m))),
            None => Value::unavailable(),
        };
        let int = |obj: &IoObject, key: &str| {
            obj.property(key)
                .and_then(|v| as_i64(&v))
                .and_then(|v| u64::try_from(v).ok())
                .map_or_else(Value::unavailable, Value::ok)
        };
        let busy = match (
            counter(&stats, "Total Time (Read)").get(),
            counter(&stats, "Total Time (Write)").get(),
        ) {
            (Some(r), Some(w)) => Value::ok(r.saturating_add(w)),
            _ => Value::unavailable(),
        };
        out.push(DiskRecord {
            name: Value::ok(text("Product Name").get().unwrap_or_else(|| bsd.clone())),
            model: text("Product Name"),
            vendor: text("Vendor Name"),
            serial: text("Serial Number"),
            bus: protocol.map_or_else(Value::unavailable, Value::ok),
            capacity: int(&media, "Size"),
            kind,
            system: Value::from_result(root.clone().map(|r| r == bsd)),
            logical_block: int(&media, "Preferred Block Size"),
            read_bytes: counter(&stats, "Bytes (Read)"),
            write_bytes: counter(&stats, "Bytes (Write)"),
            reads: counter(&stats, "Operations (Read)"),
            writes: counter(&stats, "Operations (Write)"),
            read_time_ns: counter(&stats, "Total Time (Read)"),
            write_time_ns: counter(&stats, "Total Time (Write)"),
            busy_time_ns: busy,
            id: bsd,
        });
    }
    Ok(out)
}

/// The child IOMedia with `Whole` = true.
fn whole_media(driver: &IoObject) -> Option<IoObject> {
    driver
        .children(SERVICE_PLANE)
        .find(|c| c.conforms_to(c"IOMedia") && c.property("Whole").and_then(|v| as_bool(&v)) == Some(true))
}

fn is_disk_image(driver: &IoObject) -> bool {
    let mut cur = driver.parent(SERVICE_PLANE);
    for _ in 0..4 {
        let Some(obj) = cur else {
            return false;
        };
        let class = obj.property("IOClass").and_then(|v| as_string(&v)).unwrap_or_default();
        if class.contains("HDIX") || class.contains("DiskImage") {
            return true;
        }
        cur = obj.parent(SERVICE_PLANE);
    }
    false
}

/// `statfs("/")` → device node.
fn root_device() -> Result<String, State> {
    // SAFETY: an all-zero statfs is a valid out value.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: the path is NUL-terminated and `st` a valid out pointer.
    if unsafe { libc::statfs(c"/".as_ptr(), &mut st) } != 0 {
        return Err(errno_state(errno()));
    }
    Ok(c_chars_to_string(&st.f_mntfromname))
}

/// Mounted, browsable volumes via `getfsstat(MNT_NOWAIT)`.
fn read_volumes(
    buf: &mut Vec<libc::statfs>,
    mut owner: impl FnMut(&str) -> Option<String>,
) -> Result<Vec<VolumeRecord>, String> {
    // SAFETY: a null buffer asks for the count only.
    let n = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if n < 0 {
        return Err(format!("getfsstat failed (errno {})", errno()));
    }
    let cap = n as usize + 4;
    buf.clear();
    // SAFETY: an all-zero statfs is a valid value.
    buf.resize(cap, unsafe { std::mem::zeroed() });
    let bytes = (cap * std::mem::size_of::<libc::statfs>()) as i32;
    // SAFETY: `buf` has room for `cap` records, `bytes` is their size.
    let got = unsafe { libc::getfsstat(buf.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
    if got < 0 {
        return Err(format!("getfsstat failed (errno {})", errno()));
    }
    let mut out = Vec::new();
    for st in &buf[..(got as usize).min(cap)] {
        if st.f_flags & libc::MNT_DONTBROWSE as u32 != 0 || st.f_blocks == 0 {
            continue;
        }
        let mount = c_chars_to_string(&st.f_mntonname);
        let from = c_chars_to_string(&st.f_mntfromname);
        let bsize = u64::from(st.f_bsize);
        let capacity = st.f_blocks.saturating_mul(bsize);
        let free = st.f_bavail.saturating_mul(bsize);
        let name = if mount == "/" {
            "Macintosh HD".to_string()
        } else {
            mount.rsplit('/').next().unwrap_or(&mount).to_string()
        };
        out.push(VolumeRecord {
            id: from.clone(),
            name: Value::ok(name),
            fs: Value::ok(c_chars_to_string(&st.f_fstypename)),
            disk_id: owner(&from).map_or_else(Value::not_applicable, Value::ok),
            capacity: Value::ok(capacity),
            free: Value::ok(free),
            used: Value::ok(capacity.saturating_sub(free)),
            boot: mount == "/",
            mount: Value::ok(mount),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_disk_names() {
        assert_eq!(whole_disk("/dev/disk3s1s1").as_deref(), Some("disk3"));
        assert_eq!(whole_disk("disk12").as_deref(), Some("disk12"));
        assert_eq!(whole_disk("/dev/rdisk0s2").as_deref(), Some("disk0"));
        assert_eq!(whole_disk("map auto_home"), None);
        assert_eq!(whole_disk("/dev/diskx"), None);
    }

    #[test]
    fn bsd_names() {
        assert_eq!(bsd_name("/dev/disk3s1s1"), Some("disk3s1s1"));
        assert_eq!(bsd_name("map auto_home"), None);
        assert_eq!(bsd_name("/dev/fd"), None);
    }

    #[test]
    fn medium_kinds() {
        assert_eq!(medium_kind("Solid State"), DiskKind::Ssd);
        assert_eq!(medium_kind("Rotational"), DiskKind::Hdd);
        assert_eq!(medium_kind("?"), DiskKind::Unknown);
    }
}
