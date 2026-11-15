//! Device list and the persisted selection.

use insider_core::Frame as EngineFrame;
use insider_core::raw::{CoreClass, NetKind};

use crate::settings::Settings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Cpu,
    Memory,
    Disk,
    Network,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Cpu, Kind::Memory, Kind::Disk, Kind::Network];

    pub fn from_token(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.token() == s)
    }

    pub fn token(self) -> &'static str {
        match self {
            Kind::Cpu => "cpu",
            Kind::Memory => "memory",
            Kind::Disk => "disk",
            Kind::Network => "network",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub kind: Kind,
    /// persistent id: disk id or interface name; empty for cpu, memory and combined rows
    pub id: String,
    /// `CPU`, `Disk 0`, `Wi-Fi`
    pub title: String,
    /// short os name beside the title (`disk0`, `en0`); empty when none
    pub tag: String,
    /// model / adapter text shown in the panel frame
    pub subtitle: String,
}

impl Device {
    fn new(kind: Kind, id: &str, title: impl Into<String>, tag: &str, subtitle: impl Into<String>) -> Self {
        Self {
            kind,
            id: id.into(),
            title: title.into(),
            tag: tag.into(),
            subtitle: subtitle.into(),
        }
    }

    pub fn combined(&self) -> bool {
        matches!(self.kind, Kind::Disk | Kind::Network) && self.id.is_empty()
    }

    /// stable image-slot key part
    pub fn key(&self) -> String {
        format!("{}.{}", self.kind.token(), self.id)
    }
}

pub fn net_kind_label(k: Option<NetKind>) -> &'static str {
    match k {
        Some(NetKind::Ethernet) => "Ethernet",
        Some(NetKind::Wifi) => "Wi-Fi",
        Some(NetKind::Cellular) => "Cellular",
        Some(NetKind::Loopback) => "Loopback",
        Some(NetKind::Virtual) => "Virtual",
        Some(NetKind::Other) | None => "Network",
    }
}

/// Rows in list order: CPU, Memory, disks (or one combined), interfaces (or one combined).
pub fn list(frame: Option<&EngineFrame>, s: &Settings) -> Vec<Device> {
    let model = frame
        .and_then(|f| f.snapshot.cpu_static.shown_ref())
        .and_then(|c| c.model.shown())
        .unwrap_or_default();
    let total = frame
        .and_then(|f| f.derived.memory.total.shown())
        .map(|b| insider_render::format::bytes(b as f64))
        .unwrap_or_default();
    let mut out = vec![
        Device::new(Kind::Cpu, "", "CPU", "", model),
        Device::new(Kind::Memory, "", "Memory", "", total),
    ];
    let Some(fr) = frame else {
        return out;
    };
    let disks = &fr.derived.disks;
    if !disks.is_empty() {
        if s.combined_disks {
            let n = disks.len();
            let sub = if n == 1 {
                "1 disk".to_string()
            } else {
                format!("{n} disks")
            };
            out.push(Device::new(Kind::Disk, "", "Disk", "", sub));
        } else {
            for (i, d) in disks.iter().enumerate() {
                let rec = fr.snapshot.disk_records().iter().find(|r| r.id == d.id);
                let sub = rec
                    .and_then(|r| r.model.shown().or_else(|| r.name.shown()))
                    .unwrap_or_default();
                out.push(Device::new(Kind::Disk, &d.id, format!("Disk {i}"), &d.id, sub));
            }
        }
    }
    let nets = &fr.derived.nets;
    if !nets.is_empty() {
        if s.combined_network {
            let n = nets.len();
            let sub = if n == 1 {
                "1 adapter".to_string()
            } else {
                format!("{n} adapters")
            };
            out.push(Device::new(Kind::Network, "", "Network", "", sub));
        } else {
            for n in nets {
                let rec = fr.snapshot.net_if_records().iter().find(|r| r.name == n.name);
                let label = net_kind_label(rec.and_then(|r| r.kind.shown()));
                let sub = rec.and_then(|r| r.display_name.shown()).unwrap_or_default();
                out.push(Device::new(Kind::Network, &n.name, label, &n.name, sub));
            }
        }
    }
    out
}

/// `(kind, id)` from the settings file; defaults `cpu`, "".
pub fn persisted(s: &Settings) -> (String, String) {
    (
        s.performance_selected_device_kind.clone(),
        s.performance_selected_device_id.clone(),
    )
}

/// Exact kind + id; a gone device → first of its kind; a gone kind → first row.
pub fn resolve(devs: &[Device], s: &Settings) -> usize {
    let (kind, id) = persisted(s);
    devs.iter()
        .position(|d| d.kind.token() == kind && d.id == id)
        .or_else(|| devs.iter().position(|d| d.kind.token() == kind))
        .unwrap_or(0)
}

/// Row for a navigation target: `kind`, `kind:id` or a bare device id. A gone id of a known kind
/// falls back to the first device of that kind; `None` when nothing fits.
pub fn find(devs: &[Device], target: &str) -> Option<usize> {
    let (kind, id) = match target.split_once(':') {
        Some((k, id)) => (Some(k), Some(id)),
        None if Kind::from_token(target).is_some() => (Some(target), None),
        None => (None, Some(target)),
    };
    let by_id = |id: &str| {
        devs.iter()
            .position(|d| d.id == id && kind.is_none_or(|k| d.kind.token() == k))
    };
    let by_kind = |k: &str| devs.iter().position(|d| d.kind.token() == k);
    match (kind, id) {
        (Some(k), Some(id)) => by_id(id).or_else(|| by_kind(k)),
        (Some(k), None) => by_kind(k),
        (None, Some(id)) => by_id(id),
        (None, None) => None,
    }
}

pub fn store(s: &mut Settings, kind: Kind, id: &str) {
    s.performance_selected_device_kind = kind.token().into();
    s.performance_selected_device_id = id.into();
}

/// Both performance and efficiency cores present.
pub fn hybrid(frame: Option<&EngineFrame>) -> bool {
    frame.is_some_and(|f| {
        let c = &f.derived.cpu.classes;
        c.contains(&CoreClass::Performance) && c.contains(&CoreClass::Efficiency)
    })
}
