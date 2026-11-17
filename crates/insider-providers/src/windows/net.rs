//! Network interfaces.

use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr};

use insider_core::raw::{NetIfRecord, NetKind};
use insider_core::value::Value;
use windows_sys::Win32::Foundation::NO_ERROR;
use windows_sys::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetIfEntry2, GetIfTable2Ex, GetUnicastIpAddressTable, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211,
    IF_TYPE_SOFTWARE_LOOPBACK, MIB_IF_ROW2, MIB_IF_TABLE2, MIB_UNICASTIPADDRESS_ROW, MIB_UNICASTIPADDRESS_TABLE,
    MibIfTableRaw,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC};

use super::win::from_wide;

const MAX_ROWS: u32 = 131_072;
/// FilterInterface bit of `InterfaceAndOperStatusFlags` (HardwareInterface is bit 0, not read).
const FILTER_INTERFACE: u8 = 1 << 1;
const IF_TYPE_PPP: u32 = 23;
const IF_TYPE_TUNNEL: u32 = 131;
const IF_TYPE_WWANPP: u32 = 243;
const IF_TYPE_WWANPP2: u32 = 244;

pub fn classify(if_type: u32) -> NetKind {
    match if_type {
        IF_TYPE_ETHERNET_CSMACD => NetKind::Ethernet,
        IF_TYPE_IEEE80211 => NetKind::Wifi,
        IF_TYPE_WWANPP | IF_TYPE_WWANPP2 => NetKind::Cellular,
        IF_TYPE_SOFTWARE_LOOPBACK => NetKind::Loopback,
        IF_TYPE_PPP | IF_TYPE_TUNNEL => NetKind::Virtual,
        _ => NetKind::Other,
    }
}

pub fn keep(if_type: u32, oper_up: bool, flags: u8, mac_len: u32, has_unicast: bool) -> bool {
    if !oper_up || if_type == IF_TYPE_SOFTWARE_LOOPBACK || flags & FILTER_INTERFACE != 0 {
        return false;
    }
    if if_type == IF_TYPE_ETHERNET_CSMACD || if_type == IF_TYPE_IEEE80211 {
        return mac_len != 0 || has_unicast;
    }
    true
}

/// `xx:xx:…` for length 1..32, else none.
pub fn format_mac(addr: &[u8], len: u32) -> Option<String> {
    let len = usize::try_from(len)
        .ok()
        .filter(|&l| (1..=32).contains(&l) && l <= addr.len())?;
    Some(
        addr[..len]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(":"),
    )
}

#[derive(Default)]
struct Addrs {
    v4: Option<String>,
    v6: Option<String>,
}

/// First IPv4 and IPv6 per interface LUID.
fn unicast() -> Option<HashMap<u64, Addrs>> {
    let mut table: *mut MIB_UNICASTIPADDRESS_TABLE = std::ptr::null_mut();
    // SAFETY: `table` is a valid out pointer; the result is freed below with FreeMibTable.
    if unsafe { GetUnicastIpAddressTable(AF_UNSPEC, &mut table) } != NO_ERROR || table.is_null() {
        return None;
    }
    let _guard = MibTable(table.cast());
    // SAFETY: the table is valid until freed; NumEntries rows follow the header.
    let rows: &[MIB_UNICASTIPADDRESS_ROW] =
        unsafe { std::slice::from_raw_parts((&raw const (*table).Table).cast(), (*table).NumEntries as usize) };
    let mut out: HashMap<u64, Addrs> = HashMap::new();
    for r in rows {
        // SAFETY: NET_LUID_LH is a union over one u64; si_family is the common first field of SOCKADDR_INET.
        let (luid, family) = unsafe { (r.InterfaceLuid.Value, r.Address.si_family) };
        let e = out.entry(luid).or_default();
        if family == AF_INET && e.v4.is_none() {
            // SAFETY: family is AF_INET, so Ipv4 is the active member.
            let a = unsafe { r.Address.Ipv4.sin_addr.S_un.S_addr };
            e.v4 = Some(Ipv4Addr::from(u32::from_be(a)).to_string());
        } else if family == AF_INET6 && e.v6.is_none() {
            // SAFETY: family is AF_INET6, so Ipv6 is the active member.
            let b = unsafe { r.Address.Ipv6.sin6_addr.u.Byte };
            e.v6 = Some(Ipv6Addr::from(b).to_string());
        }
    }
    Some(out)
}

/// An IP Helper table freed with `FreeMibTable` on drop.
struct MibTable(*const std::ffi::c_void);

impl Drop for MibTable {
    fn drop(&mut self) {
        // SAFETY: the pointer came from an IP Helper table call and is freed once.
        unsafe { FreeMibTable(self.0) };
    }
}

fn record(row: &MIB_IF_ROW2, addrs: Option<&Addrs>) -> NetIfRecord {
    let list = |a: Option<&String>| Value::ok(a.into_iter().cloned().collect::<Vec<_>>());
    NetIfRecord {
        name: from_wide(&row.Alias),
        display_name: Value::not_applicable(),
        kind: Value::ok(classify(row.Type)),
        up: Value::ok(row.OperStatus == IfOperStatusUp),
        mac: format_mac(&row.PhysicalAddress, row.PhysicalAddressLength).map_or_else(Value::unavailable, Value::ok),
        ipv4: list(addrs.and_then(|a| a.v4.as_ref())),
        ipv6: list(addrs.and_then(|a| a.v6.as_ref())),
        link_speed_bps: Value::ok(row.TransmitLinkSpeed),
        rx_bytes: Value::ok(row.InOctets),
        tx_bytes: Value::ok(row.OutOctets),
        rx_packets: Value::ok(row.InUcastPkts.saturating_add(row.InNUcastPkts)),
        tx_packets: Value::ok(row.OutUcastPkts.saturating_add(row.OutNUcastPkts)),
    }
}

pub struct NetCollector {}

impl NetCollector {
    pub fn new() -> Self {
        NetCollector {}
    }

    pub fn read(&mut self) -> Result<Vec<NetIfRecord>, String> {
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        // SAFETY: `table` is a valid out pointer; the result is freed by the guard below.
        let rc = unsafe { GetIfTable2Ex(MibIfTableRaw, &mut table) };
        if rc != NO_ERROR || table.is_null() {
            return Err(format!("GetIfTable2Ex failed ({rc})"));
        }
        let _guard = MibTable(table.cast());
        // SAFETY: the table is valid until freed.
        let n = unsafe { (*table).NumEntries };
        if n > MAX_ROWS {
            return Err("Network-interface count exceeded safety limit".to_string());
        }
        // SAFETY: NumEntries rows follow the header and live until the guard frees the table.
        let rows: &[MIB_IF_ROW2] =
            unsafe { std::slice::from_raw_parts((&raw const (*table).Table).cast(), n as usize) };
        let addrs = unicast().unwrap_or_default();
        let mut out = Vec::new();
        for r in rows {
            // SAFETY: NET_LUID_LH is a union over one u64.
            let luid = unsafe { r.InterfaceLuid.Value };
            let a = addrs.get(&luid);
            let has_unicast = a.is_some_and(|a| a.v4.is_some() || a.v6.is_some());
            let flags = r.InterfaceAndOperStatusFlags._bitfield;
            if !keep(
                r.Type,
                r.OperStatus == IfOperStatusUp,
                flags,
                r.PhysicalAddressLength,
                has_unicast,
            ) {
                continue;
            }
            // kept rows re-read for fresh counters; on failure the table row is used
            let mut fresh = *r;
            // SAFETY: `fresh` is a valid row with InterfaceLuid set, as GetIfEntry2 requires.
            let row = if unsafe { GetIfEntry2(&mut fresh) } == NO_ERROR {
                &fresh
            } else {
                r
            };
            out.push(record(row, a));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(classify(6), NetKind::Ethernet);
        assert_eq!(classify(71), NetKind::Wifi);
        assert_eq!(classify(23), NetKind::Virtual);
        assert_eq!(classify(131), NetKind::Virtual);
        assert_eq!(classify(243), NetKind::Cellular);
        assert_eq!(classify(244), NetKind::Cellular);
        assert_eq!(classify(24), NetKind::Loopback);
        assert_eq!(classify(1), NetKind::Other);
    }

    #[test]
    fn kept() {
        assert!(keep(6, true, 0, 6, false));
        assert!(keep(71, true, 0, 0, true));
        assert!(!keep(6, true, 0, 0, false));
        assert!(!keep(6, false, 0, 6, true));
        assert!(!keep(24, true, 0, 0, true));
        assert!(!keep(6, true, FILTER_INTERFACE, 6, true));
        assert!(keep(6, true, 1, 6, false));
        assert!(keep(131, true, 0, 0, false));
    }

    #[test]
    fn macs() {
        let a = [0x00, 0x1a, 0xFF, 0x10, 0x20, 0x30, 0, 0];
        assert_eq!(format_mac(&a, 6).as_deref(), Some("00:1a:ff:10:20:30"));
        assert_eq!(format_mac(&a, 1).as_deref(), Some("00"));
        assert_eq!(format_mac(&a, 0), None);
        assert_eq!(format_mac(&a, 9), None);
        assert_eq!(format_mac(&[0u8; 40], 33), None);
    }
}
