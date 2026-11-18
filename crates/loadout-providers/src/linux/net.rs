//! Network interfaces.

use std::path::Path;

use loadout_core::raw::{NetIfRecord, NetKind};
use loadout_core::value::Value;

use super::procfs::{attr, read_capped};
use crate::unix::read_addrs;

const SYS_NET: &str = "/sys/class/net";
const MAX_NET_DEV: u64 = 8 << 20;
const MAX_IFS: usize = 65_535;

/// One `/proc/net/dev` row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetDev {
    pub name: String,
    pub rx_bytes: u64,
    pub rx_packets: u64,
    pub tx_bytes: u64,
    pub tx_packets: u64,
}

/// Rows with ≥ 16 numeric fields; `lo` skipped.
pub fn parse_net_dev(text: &str) -> Result<Vec<NetDev>, String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name == "lo" || name.is_empty() {
            continue;
        }
        let f: Vec<u64> = rest.split_whitespace().map_while(|t| t.parse().ok()).collect();
        if f.len() < 16 {
            continue;
        }
        if out.len() >= MAX_IFS {
            return Err("Network-interface count exceeded safety limit".to_string());
        }
        out.push(NetDev {
            name: name.to_string(),
            rx_bytes: f[0],
            rx_packets: f[1],
            tx_bytes: f[8],
            tx_packets: f[9],
        });
    }
    Ok(out)
}

/// `speed` (Mb/s) → bit/s; 0 → ok 0, negative or unreadable → unavailable.
pub fn link_speed(text: Option<&str>) -> Value<u64> {
    match text.and_then(|t| t.trim().parse::<i64>().ok()) {
        Some(0) => Value::ok(0),
        Some(n) if n > 0 => Value::ok(u64::try_from(n).unwrap_or(0).saturating_mul(1_000_000)),
        _ => Value::unavailable(),
    }
}

pub fn classify(wireless: bool, uevent: Option<&str>, has_device: bool) -> NetKind {
    let wlan = uevent.is_some_and(|u| u.lines().any(|l| l.trim() == "DEVTYPE=wlan"));
    if wireless || wlan {
        NetKind::Wifi
    } else if has_device {
        NetKind::Ethernet
    } else {
        NetKind::Virtual
    }
}

fn kind_of(dir: &Path) -> NetKind {
    let wireless = dir.join("phy80211").exists() || dir.join("wireless").exists();
    let uevent = read_capped(dir.join("uevent"), 64 * 1024).ok();
    classify(wireless, uevent.as_deref(), dir.join("device").exists())
}

fn no_link(_: &libc::sockaddr) -> Option<String> {
    None
}

pub struct NetCollector {}

impl NetCollector {
    pub fn new() -> Self {
        NetCollector {}
    }

    pub fn read(&mut self) -> Result<Vec<NetIfRecord>, String> {
        let text = read_capped("/proc/net/dev", MAX_NET_DEV)
            .map_err(|_| "procfs network statistics unavailable".to_string())?;
        let rows = parse_net_dev(&text)?;
        let mut addrs = read_addrs(no_link);
        Ok(rows
            .into_iter()
            .map(|r| {
                let dir = Path::new(SYS_NET).join(&r.name);
                let a = addrs.remove(&r.name).unwrap_or_default();
                NetIfRecord {
                    display_name: Value::not_applicable(),
                    kind: Value::ok(kind_of(&dir)),
                    up: attr(dir.join("operstate")).map_or_else(Value::unavailable, |s| Value::ok(s == "up")),
                    mac: attr(dir.join("address")).map_or_else(Value::unavailable, Value::ok),
                    ipv4: Value::ok(a.v4),
                    ipv6: Value::ok(a.v6),
                    link_speed_bps: link_speed(attr(dir.join("speed")).as_deref()),
                    rx_bytes: Value::ok(r.rx_bytes),
                    tx_bytes: Value::ok(r.tx_bytes),
                    rx_packets: Value::ok(r.rx_packets),
                    tx_packets: Value::ok(r.tx_packets),
                    name: r.name,
                }
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn net_dev() {
        let t = "Inter-|   Receive                                                |  Transmit\n \
                 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls \
                 carrier compressed\n    \
                 lo: 500 5 0 0 0 0 0 0 500 5 0 0 0 0 0 0\n  \
                 eth0: 1000 10 0 0 0 0 0 0 2000 20 0 0 0 0 0 0\n\
                 wlan0:7 1 0 0 0 0 0 0 9 2 0 0 0 0 0 0\n\
                 short: 1 2 3\n";
        let r = parse_net_dev(t).unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!(
            r[0],
            NetDev {
                name: "eth0".into(),
                rx_bytes: 1000,
                rx_packets: 10,
                tx_bytes: 2000,
                tx_packets: 20
            }
        );
        assert_eq!((r[1].name.as_str(), r[1].rx_bytes, r[1].tx_packets), ("wlan0", 7, 2));
    }

    #[test]
    fn speeds() {
        assert_eq!(link_speed(Some("1000")), Value::ok(1_000_000_000));
        assert_eq!(link_speed(Some("0")), Value::ok(0));
        assert!(!link_speed(Some("-1")).has_value());
        assert!(!link_speed(None).has_value());
        assert!(!link_speed(Some("x")).has_value());
    }

    #[test]
    fn kinds() {
        assert_eq!(classify(true, None, true), NetKind::Wifi);
        assert_eq!(
            classify(false, Some("INTERFACE=wl0\nDEVTYPE=wlan\n"), false),
            NetKind::Wifi
        );
        assert_eq!(classify(false, Some("INTERFACE=eth0\n"), true), NetKind::Ethernet);
        assert_eq!(classify(false, None, false), NetKind::Virtual);
    }
}
