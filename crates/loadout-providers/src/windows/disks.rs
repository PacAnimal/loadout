//! Physical disks and volumes.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::mem::{offset_of, size_of};

use loadout_core::raw::{DiskRecord, VolumeRecord};
use loadout_core::value::Value;
use windows_sys::Win32::Foundation::{ERROR_NO_MORE_FILES, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FindFirstVolumeW, FindNextVolumeW,
    FindVolumeClose, GetDiskFreeSpaceExW, GetVolumeInformationW, GetVolumePathNamesForVolumeNameW,
    IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, OPEN_EXISTING, QueryDosDeviceW,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DISK_EXTENT, DISK_GEOMETRY_EX, DISK_PERFORMANCE, DRIVE_LAYOUT_INFORMATION_EX, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
    IOCTL_DISK_GET_DRIVE_LAYOUT_EX, IOCTL_DISK_PERFORMANCE, IOCTL_STORAGE_QUERY_PROPERTY, PARTITION_STYLE_GPT,
    PARTITION_STYLE_MBR, PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY,
    StorageDeviceProperty, VOLUME_DISK_EXTENTS,
};
use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows_sys::core::GUID;

use super::win::{OwnedHandle, from_wide, last_error, to_wide};

// `\\.\PhysicalDriveN` probed for N below this; numbers can have gaps, so no early stop
const MAX_DRIVES: u32 = 64;
/// 100 ns ticks → ns.
const TICK_NS: u64 = 100;
const IDLE_SLACK_TICKS: u64 = 20_000;
const BUS_LABELS: [&str; 19] = [
    "SCSI",
    "ATAPI",
    "ATA",
    "IEEE 1394",
    "SSA",
    "Fibre Channel",
    "USB",
    "RAID",
    "iSCSI",
    "SAS",
    "SATA",
    "SD",
    "MMC",
    "Virtual",
    "File-backed virtual",
    "Storage Spaces",
    "NVMe",
    "Storage-class memory",
    "UFS",
];

pub fn bus_label(bus: i32) -> Option<&'static str> {
    usize::try_from(bus)
        .ok()?
        .checked_sub(1)
        .and_then(|i| BUS_LABELS.get(i).copied())
}

/// A NUL-terminated ASCII string at `off` in a descriptor; 0 or out of range → none.
pub fn descriptor_string(buf: &[u8], off: u32) -> Option<String> {
    let off = usize::try_from(off).ok().filter(|&o| o > 0 && o < buf.len())?;
    let rest = &buf[off..];
    let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    let s = String::from_utf8_lossy(&rest[..end]).trim().to_string();
    (!s.is_empty()).then_some(s)
}

pub fn guid_text(g: &GUID) -> String {
    let d = g.data4;
    format!(
        "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        g.data1, g.data2, g.data3, d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]
    )
}

/// Identity string by precedence.
pub fn identity(partition: Option<&str>, serial: Option<&str>, model: Option<&str>, slot: u32) -> String {
    match (partition, serial, model) {
        (Some(p), _, _) => p.to_string(),
        (None, Some(s), _) => format!("serial:{s}"),
        (None, None, Some(m)) => format!("model:{m}"),
        _ => format!("slot:{slot}"),
    }
}

/// `disk-<16 hex>` from 64-bit FNV-1a.
pub fn disk_id(identity: &str) -> String {
    let h = identity.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("disk-{h:016x}")
}

/// Busy ticks over one interval from Δelapsed and Δidle; `None` → unavailable.
pub fn busy_delta(d_elapsed: i64, d_idle: i64) -> Option<u64> {
    let (e, i) = (u64::try_from(d_elapsed).ok()?, u64::try_from(d_idle).ok()?);
    match e.checked_sub(i) {
        Some(b) => Some(b),
        None if i - e < IDLE_SLACK_TICKS => Some(0),
        None => None,
    }
}

/// Floppy and CD-ROM device names are skipped.
pub fn skip_device(target: &str) -> bool {
    let t = target.to_ascii_lowercase();
    t.contains("\\cdrom") || t.contains("\\floppy")
}

/// First path of a NUL-separated, double-NUL-terminated list.
pub fn first_multi_sz(buf: &[u16]) -> Option<String> {
    let s = from_wide(buf);
    (!s.is_empty()).then_some(s)
}

/// `C:\Windows` → `C:\`.
pub fn drive_root(dir: &str) -> Option<String> {
    let b = dir.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':').then(|| format!("{}\\", &dir[..2]))
}

/// Label, or the mount without its trailing backslash when the volume has none.
// an unlabelled volume is named by its mount (e.g. `D:`)
pub fn volume_name(label: &str, mount: &str) -> String {
    if label.trim().is_empty() {
        mount.trim_end_matches('\\').to_string()
    } else {
        label.trim().to_string()
    }
}

fn open_device(path: &str) -> Option<OwnedHandle> {
    let w = to_wide(path);
    // SAFETY: `w` is NUL-terminated; access 0 opens for device queries only; no template handle.
    let h = unsafe {
        CreateFileW(
            w.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    OwnedHandle::new(h)
}

/// DeviceIoControl into an 8-byte aligned buffer; returns the bytes written.
fn ioctl<I>(h: &OwnedHandle, code: u32, input: Option<&I>, out: &mut [u64]) -> Option<usize> {
    let (inp, in_len) = input.map_or((std::ptr::null(), 0), |i| {
        (std::ptr::from_ref(i).cast::<c_void>(), size_of::<I>())
    });
    let mut got = 0u32;
    // SAFETY: the handle is open; input and output pointers are valid for the lengths given; synchronous call.
    let ok = unsafe {
        DeviceIoControl(
            h.raw(),
            code,
            inp,
            u32::try_from(in_len).ok()?,
            out.as_mut_ptr().cast(),
            u32::try_from(size_of_val(out)).ok()?,
            &mut got,
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(got as usize)
}

/// A `T` from the start of an ioctl buffer when at least `need` bytes were written.
fn read_as<T: Copy>(buf: &[u64], got: usize, need: usize) -> Option<T> {
    (got >= need && size_of_val(buf) >= size_of::<T>()).then(|| {
        // SAFETY: the buffer holds at least size_of::<T>() bytes and T is a plain C struct.
        unsafe { std::ptr::read_unaligned(buf.as_ptr().cast::<T>()) }
    })
}

fn as_bytes(buf: &[u64], got: usize) -> &[u8] {
    // SAFETY: a u64 slice is valid as bytes for its whole length; `got` is clamped to it.
    let all = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), size_of_val(buf)) };
    &all[..got.min(all.len())]
}

fn capacity(h: &OwnedHandle) -> Option<u64> {
    let mut buf = [0u64; 32];
    let got = ioctl::<()>(h, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, None, &mut buf)?;
    let g: DISK_GEOMETRY_EX = read_as(&buf, got, offset_of!(DISK_GEOMETRY_EX, Data))?;
    u64::try_from(g.DiskSize).ok().filter(|&s| s > 0)
}

#[derive(Default)]
struct Descriptor {
    model: Option<String>,
    vendor: Option<String>,
    serial: Option<String>,
    bus: Option<&'static str>,
}

fn descriptor(h: &OwnedHandle) -> Option<Descriptor> {
    let q = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut buf = [0u64; 512];
    let got = ioctl(h, IOCTL_STORAGE_QUERY_PROPERTY, Some(&q), &mut buf)?;
    let d: STORAGE_DEVICE_DESCRIPTOR = read_as(&buf, got, offset_of!(STORAGE_DEVICE_DESCRIPTOR, RawDeviceProperties))?;
    let bytes = as_bytes(&buf, got);
    Some(Descriptor {
        model: descriptor_string(bytes, d.ProductIdOffset),
        vendor: descriptor_string(bytes, d.VendorIdOffset),
        serial: descriptor_string(bytes, d.SerialNumberOffset),
        bus: bus_label(d.BusType),
    })
}

/// `gpt:<GUID>` or `mbr:<signature hex>`.
fn partition_id(h: &OwnedHandle) -> Option<String> {
    let mut buf = vec![0u64; 4096];
    let got = ioctl::<()>(h, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, None, &mut buf)?;
    let l: DRIVE_LAYOUT_INFORMATION_EX = read_as(&buf, got, offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionEntry))?;
    match l.PartitionStyle as i32 {
        PARTITION_STYLE_GPT => {
            // SAFETY: the union member read matches PartitionStyle.
            let g = unsafe { l.Anonymous.Gpt.DiskId };
            (g.data1 != 0 || g.data2 != 0 || g.data3 != 0 || g.data4 != [0; 8])
                .then(|| format!("gpt:{}", guid_text(&g)))
        }
        PARTITION_STYLE_MBR => {
            // SAFETY: the union member read matches PartitionStyle.
            let s = unsafe { l.Anonymous.Mbr.Signature };
            (s != 0).then(|| format!("mbr:{s:08x}"))
        }
        _ => None,
    }
}

/// Raw `DISK_PERFORMANCE`; any negative field → invalid.
fn performance(h: &OwnedHandle) -> Option<DISK_PERFORMANCE> {
    let mut buf = [0u64; 16];
    let got = ioctl::<()>(h, IOCTL_DISK_PERFORMANCE, None, &mut buf)?;
    let p: DISK_PERFORMANCE = read_as(&buf, got, offset_of!(DISK_PERFORMANCE, StorageDeviceNumber))?;
    let fields = [
        p.BytesRead,
        p.BytesWritten,
        p.ReadTime,
        p.WriteTime,
        p.IdleTime,
        p.QueryTime,
    ];
    fields.iter().all(|&v| v >= 0).then_some(p)
}

/// Disk numbers under a volume device path such as `\\.\C:`.
fn extents(path: &str) -> Option<Vec<u32>> {
    let h = open_device(path)?;
    let mut buf = [0u64; 128];
    let got = ioctl::<()>(&h, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, None, &mut buf)?;
    let head: VOLUME_DISK_EXTENTS = read_as(&buf, got, offset_of!(VOLUME_DISK_EXTENTS, Extents))?;
    let bytes = as_bytes(&buf, got);
    let base = offset_of!(VOLUME_DISK_EXTENTS, Extents);
    Some(
        (0..head.NumberOfDiskExtents as usize)
            .map_while(|i| {
                let off = base + i * size_of::<DISK_EXTENT>();
                let chunk = bytes.get(off..off + size_of::<DISK_EXTENT>())?;
                // SAFETY: `chunk` holds one DISK_EXTENT written by the driver.
                let e: DISK_EXTENT = unsafe { std::ptr::read_unaligned(chunk.as_ptr().cast()) };
                Some(e.DiskNumber)
            })
            .collect(),
    )
}

/// Root of the Windows directory, e.g. `C:\`.
fn windows_root() -> Option<String> {
    let mut buf = [0u16; 512];
    // SAFETY: `buf` is writable for its length in u16 units.
    let n = unsafe { GetSystemWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    (n > 0 && n < buf.len())
        .then(|| drive_root(&from_wide(&buf[..n])))
        .flatten()
}

fn drive_path(n: u32) -> String {
    format!("\\\\.\\PhysicalDrive{n}")
}

/// Stable id of drive `n` from an open handle.
fn id_of(h: &OwnedHandle, n: u32, desc: &Descriptor) -> String {
    let part = partition_id(h);
    disk_id(&identity(
        part.as_deref(),
        desc.serial.as_deref(),
        desc.model.as_deref(),
        n,
    ))
}

fn text(v: Option<String>) -> Value<String> {
    v.map_or_else(Value::unavailable, Value::ok)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Busy {
    query_time: i64,
    idle_time: i64,
    /// Cumulative busy ticks.
    total: u64,
}

/// Next busy state from one `DISK_PERFORMANCE` sample, and whether this interval's busy time is valid.
/// The core takes busy as a cumulative counter, so it is integrated here from Δelapsed − Δidle.
pub fn advance(prev: Option<Busy>, query_time: i64, idle_time: i64) -> (Busy, bool) {
    let (total, ok) = match prev {
        None => (0, true),
        Some(b) => match busy_delta(
            query_time.wrapping_sub(b.query_time),
            idle_time.wrapping_sub(b.idle_time),
        ) {
            Some(d) => (b.total.saturating_add(d), true),
            None => (b.total, false),
        },
    };
    let next = Busy {
        query_time,
        idle_time,
        total,
    };
    (next, ok)
}

/// A `FindFirstVolumeW` search, closed on drop.
struct VolumeFind(HANDLE);

impl Drop for VolumeFind {
    fn drop(&mut self) {
        // SAFETY: the search handle came from FindFirstVolumeW and is closed once.
        unsafe { FindVolumeClose(self.0) };
    }
}

pub struct DiskCollector {
    busy: HashMap<String, Busy>,
}

impl DiskCollector {
    pub fn new() -> Self {
        DiskCollector { busy: HashMap::new() }
    }

    pub fn disks(&mut self) -> Result<Vec<DiskRecord>, String> {
        let system = windows_root().and_then(|r| extents(&format!("\\\\.\\{}", r.trim_end_matches('\\'))));
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for n in 0..MAX_DRIVES {
            let Some(h) = open_device(&drive_path(n)) else {
                continue;
            };
            let desc = descriptor(&h).unwrap_or_default();
            let id = id_of(&h, n, &desc);
            let mut rec = DiskRecord {
                name: Value::ok(format!("PhysicalDrive{n}")),
                capacity: capacity(&h).map_or_else(Value::unavailable, Value::ok),
                system: system
                    .as_ref()
                    .map_or_else(Value::unavailable, |s| Value::ok(s.contains(&n))),
                model: text(desc.model),
                vendor: text(desc.vendor),
                serial: text(desc.serial),
                bus: text(desc.bus.map(str::to_string)),
                ..Default::default()
            };
            match performance(&h) {
                Some(p) => {
                    let (b, ok) = advance(self.busy.get(&id).copied(), p.QueryTime, p.IdleTime);
                    self.busy.insert(id.clone(), b);
                    let u = |v: i64| Value::ok(u64::try_from(v).unwrap_or(0));
                    let ns = |v: i64| Value::ok(u64::try_from(v).unwrap_or(0).saturating_mul(TICK_NS));
                    rec.read_bytes = u(p.BytesRead);
                    rec.write_bytes = u(p.BytesWritten);
                    rec.reads = Value::ok(u64::from(p.ReadCount));
                    rec.writes = Value::ok(u64::from(p.WriteCount));
                    rec.read_time_ns = ns(p.ReadTime);
                    rec.write_time_ns = ns(p.WriteTime);
                    rec.busy_time_ns = if ok {
                        Value::ok(b.total.saturating_mul(TICK_NS))
                    } else {
                        Value::unavailable()
                    };
                }
                None => {
                    rec.read_bytes = Value::unavailable();
                    rec.write_bytes = Value::unavailable();
                    rec.reads = Value::unavailable();
                    rec.writes = Value::unavailable();
                    rec.read_time_ns = Value::unavailable();
                    rec.write_time_ns = Value::unavailable();
                    rec.busy_time_ns = Value::unavailable();
                }
            }
            rec.logical_block = Value::not_supported();
            rec.kind = Value::not_supported();
            seen.insert(id.clone());
            rec.id = id;
            out.push(rec);
        }
        self.busy.retain(|id, _| seen.contains(id));
        Ok(out)
    }

    pub fn volumes(&mut self) -> Result<Vec<VolumeRecord>, String> {
        let boot = windows_root();
        let mut ids: HashMap<u32, Option<String>> = HashMap::new();
        let mut name = [0u16; 64];
        // SAFETY: `name` is writable for its length in u16 units.
        let h = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
        if h == INVALID_HANDLE_VALUE {
            return Err(format!("FindFirstVolumeW failed ({})", last_error()));
        }
        let find = VolumeFind(h);
        let mut out = Vec::new();
        loop {
            let guid = from_wide(&name);
            if let Some(v) = volume(&guid, boot.as_deref(), &mut ids) {
                out.push(v);
            }
            // SAFETY: `find` is an open search handle; `name` is writable for its length.
            if unsafe { FindNextVolumeW(find.0, name.as_mut_ptr(), name.len() as u32) } == 0 {
                let e = last_error();
                if e == ERROR_NO_MORE_FILES {
                    break;
                }
                return Err(format!("FindNextVolumeW failed ({e})"));
            }
        }
        Ok(out)
    }
}

/// One volume row from its `\\?\Volume{…}\` path.
fn volume(guid: &str, boot: Option<&str>, ids: &mut HashMap<u32, Option<String>>) -> Option<VolumeRecord> {
    let bare = guid.strip_prefix("\\\\?\\")?.trim_end_matches('\\');
    let dev = to_wide(bare);
    let mut target = [0u16; 512];
    // SAFETY: `dev` is NUL-terminated; `target` is writable for its length.
    let n = unsafe { QueryDosDeviceW(dev.as_ptr(), target.as_mut_ptr(), target.len() as u32) };
    if n > 0 && skip_device(&from_wide(&target)) {
        return None;
    }
    let gw = to_wide(guid);
    let mut paths = [0u16; 1024];
    let mut len = 0u32;
    // SAFETY: `gw` is NUL-terminated; `paths` is writable for its length; `len` is a valid out pointer.
    let ok = unsafe { GetVolumePathNamesForVolumeNameW(gw.as_ptr(), paths.as_mut_ptr(), paths.len() as u32, &mut len) };
    let mount = if ok != 0 { first_multi_sz(&paths)? } else { return None };
    let mw = to_wide(&mount);
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: `mw` is NUL-terminated; the three out pointers are valid.
    if unsafe { GetDiskFreeSpaceExW(mw.as_ptr(), &mut avail, &mut total, &mut free) } == 0 || total == 0 {
        return None;
    }
    let mut label = [0u16; 261];
    // SAFETY: `mw` is NUL-terminated; `label` is writable for its length; unused outputs are null.
    let got_label = unsafe {
        GetVolumeInformationW(
            mw.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    } != 0;
    let disk_id = match extents(&format!("\\\\.\\{bare}")).and_then(|e| e.first().copied()) {
        Some(d) => ids
            .entry(d)
            .or_insert_with(|| {
                let h = open_device(&drive_path(d))?;
                Some(id_of(&h, d, &descriptor(&h).unwrap_or_default()))
            })
            .clone()
            .map_or_else(Value::unavailable, Value::ok),
        None => Value::unavailable(),
    };
    Some(VolumeRecord {
        id: guid.to_string(),
        name: if got_label {
            Value::ok(volume_name(&from_wide(&label), &mount))
        } else {
            Value::unavailable()
        },
        fs: Value::not_supported(),
        disk_id,
        capacity: Value::ok(total),
        free: Value::ok(free),
        used: Value::ok(total.saturating_sub(free)),
        boot: boot.is_some_and(|b| b.eq_ignore_ascii_case(&mount)),
        mount: Value::ok(mount),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buses() {
        assert_eq!(bus_label(0), None);
        assert_eq!(bus_label(1), Some("SCSI"));
        assert_eq!(bus_label(11), Some("SATA"));
        assert_eq!(bus_label(17), Some("NVMe"));
        assert_eq!(bus_label(19), Some("UFS"));
        assert_eq!(bus_label(20), None);
        assert_eq!(bus_label(-1), None);
    }

    #[test]
    fn descriptor_strings() {
        let buf = b"\0\0\0\0  Samsung SSD \0XYZ\0   \0";
        assert_eq!(descriptor_string(buf, 4).as_deref(), Some("Samsung SSD"));
        assert_eq!(descriptor_string(buf, 19).as_deref(), Some("XYZ"));
        assert_eq!(descriptor_string(buf, 22), None);
        assert_eq!(descriptor_string(buf, 0), None);
        assert_eq!(descriptor_string(buf, 999), None);
        assert_eq!(descriptor_string(b"\0\0AB", 2).as_deref(), Some("AB"));
    }

    #[test]
    fn ids() {
        assert_eq!(identity(Some("gpt:X"), Some("s"), Some("m"), 0), "gpt:X");
        assert_eq!(identity(None, Some("s"), Some("m"), 0), "serial:s");
        assert_eq!(identity(None, None, Some("m"), 0), "model:m");
        assert_eq!(identity(None, None, None, 3), "slot:3");
        assert_eq!(disk_id(""), "disk-cbf29ce484222325");
        assert_eq!(disk_id("a"), "disk-af63dc4c8601ec8c");
        let g = GUID::from_u128(0x0011_2233_4455_6677_8899_aabb_ccdd_eeff);
        assert_eq!(guid_text(&g), "00112233-4455-6677-8899-AABBCCDDEEFF");
    }

    #[test]
    fn busy() {
        assert_eq!(busy_delta(1000, 400), Some(600));
        assert_eq!(busy_delta(0, 0), Some(0));
        assert_eq!(busy_delta(1000, 1000 + 19_999), Some(0));
        assert_eq!(busy_delta(1000, 1000 + 20_000), None);
        assert_eq!(busy_delta(-1, 0), None);
        assert_eq!(busy_delta(10, -1), None);
        let (b0, ok) = advance(None, 1000, 500);
        assert!(ok);
        assert_eq!(b0.total, 0);
        let (b1, ok) = advance(Some(b0), 2000, 900);
        assert!(ok);
        assert_eq!(b1.total, 600);
        let (b2, ok) = advance(Some(b1), 2100, 900 + 100 + 30_000);
        assert!(!ok);
        assert_eq!((b2.total, b2.query_time), (600, 2100));
    }

    #[test]
    fn devices_and_paths() {
        assert!(skip_device("\\Device\\CdRom0"));
        assert!(skip_device("\\Device\\Floppy0"));
        assert!(!skip_device("\\Device\\HarddiskVolume3"));
        assert_eq!(first_multi_sz(&[67, 58, 92, 0, 68, 0, 0]).as_deref(), Some("C:\\"));
        assert_eq!(first_multi_sz(&[0, 0]), None);
        assert_eq!(drive_root("C:\\Windows").as_deref(), Some("C:\\"));
        assert_eq!(drive_root("\\\\server\\x"), None);
        assert_eq!(volume_name(" Data ", "D:\\"), "Data");
        assert_eq!(volume_name("", "D:\\"), "D:");
        assert_eq!(volume_name("", "C:\\mnt\\x\\"), "C:\\mnt\\x");
    }
}
