//! Network interfaces: 64-bit counters, flags, addresses, kind and link speed.
//!

use std::collections::HashMap;
use std::ffi::c_void;
use std::time::{Duration, Instant};

use core_foundation::array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef};
use core_foundation::base::{CFType, TCFType};
use core_foundation::string::{CFString, CFStringRef};
use insider_core::raw::{NetIfRecord, NetKind};
use insider_core::value::Value;

use super::sys::errno;

/// SystemConfiguration type map is device metadata.
const SC_TTL: Duration = Duration::from_secs(30);
/// Cap on the route-sysctl buffer.
const MAX_BUF: usize = 16 << 20;
const IFM2_MIN: usize = 160;
const IFT_ETHER: u8 = 0x06;
const IFT_PPP: u8 = 0x17;
const IFT_LOOP: u8 = 0x18;
const IFT_GIF: u8 = 0x37;
const IFT_STF: u8 = 0x39;
const IFT_L2VLAN: u8 = 0x87;
const IFT_IEEE8023ADLAG: u8 = 0x88;
const IFT_BRIDGE: u8 = 0xd1;
const IFT_CELLULAR: u8 = 0xff;

/// Kind from the SystemConfiguration type, the `ifi_type` and the name.
pub fn classify(ift: u8, name: &str, sc_type: Option<&str>) -> NetKind {
    if ift == IFT_LOOP || name.starts_with("lo") {
        return NetKind::Loopback;
    }
    match sc_type {
        Some("IEEE80211") => return NetKind::Wifi,
        Some("Ethernet") => return NetKind::Ethernet,
        Some("WWAN") => return NetKind::Cellular,
        Some("IPSec" | "Bond" | "VLAN" | "Bridge" | "6to4" | "L2TP" | "PPTP") => return NetKind::Virtual,
        _ => {}
    }
    const VIRTUAL_PREFIXES: [&str; 12] = [
        "utun", "ipsec", "gif", "stf", "bridge", "awdl", "llw", "ap", "anpi", "vmenet", "feth", "vlan",
    ];
    if ift == IFT_CELLULAR || name.starts_with("pdp_ip") {
        NetKind::Cellular
    } else if VIRTUAL_PREFIXES.iter().any(|p| name.starts_with(p))
        || matches!(
            ift,
            IFT_GIF | IFT_STF | IFT_BRIDGE | IFT_L2VLAN | IFT_IEEE8023ADLAG | IFT_PPP
        )
    {
        NetKind::Virtual
    } else if ift == IFT_ETHER {
        NetKind::Ethernet
    } else {
        NetKind::Other
    }
}

/// `aa:bb:…` from link-layer bytes.
pub fn format_mac(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            s.push(':');
        }
        s.push_str(&format!("{b:02x}"));
    }
    s
}

#[derive(Default)]
struct Addrs {
    mac: Option<String>,
    v4: Vec<String>,
    v6: Vec<String>,
}

struct ScEntry {
    kind: String,
    display: String,
}

pub struct NetCollector {
    buf: Vec<u8>,
    sc: HashMap<String, ScEntry>,
    sc_at: Option<Instant>,
}

impl NetCollector {
    pub fn new() -> Self {
        NetCollector {
            buf: Vec::new(),
            sc: HashMap::new(),
            sc_at: None,
        }
    }

    pub fn read(&mut self) -> Result<Vec<NetIfRecord>, String> {
        if self.sc_at.is_none_or(|t| t.elapsed() >= SC_TTL) {
            self.sc = sc_interfaces();
            self.sc_at = Some(Instant::now());
        }
        self.fill_iflist()?;
        let addrs = read_addrs();
        let mut out = Vec::new();
        let mut off = 0;
        let buf = &self.buf;
        while off + 4 <= buf.len() {
            let msglen = usize::from(u16::from_ne_bytes([buf[off], buf[off + 1]]));
            let mtype = buf[off + 3];
            if msglen == 0 || off + msglen > buf.len() {
                return Err("malformed route message".into());
            }
            if i32::from(mtype) == libc::RTM_IFINFO2 {
                if msglen < IFM2_MIN {
                    return Err("short if_msghdr2".into());
                }
                // SAFETY: at least sizeof(if_msghdr2) bytes remain at `off`; read_unaligned handles alignment.
                let m: libc::if_msghdr2 = unsafe { std::ptr::read_unaligned(buf[off..].as_ptr().cast()) };
                if let Some(rec) = self.record(&m, &addrs) {
                    out.push(rec);
                }
            }
            off += msglen;
        }
        Ok(out)
    }

    fn record(&self, m: &libc::if_msghdr2, addrs: &HashMap<String, Addrs>) -> Option<NetIfRecord> {
        let mut name_buf = [0 as libc::c_char; libc::IF_NAMESIZE];
        // SAFETY: `name_buf` is IF_NAMESIZE bytes as if_indextoname requires.
        let p = unsafe { libc::if_indextoname(u32::from(m.ifm_index), name_buf.as_mut_ptr()) };
        let name = super::sys::cstr_ptr(p)?;
        let d = m.ifm_data;
        let flags = m.ifm_flags;
        let sc = self.sc.get(&name);
        let a = addrs.get(&name);
        let kind = classify(d.ifi_type, &name, sc.map(|e| e.kind.as_str()));
        let baud = d.ifi_baudrate;
        Some(NetIfRecord {
            display_name: sc.map_or_else(Value::not_applicable, |e| Value::ok(e.display.clone())),
            kind: Value::ok(kind),
            up: Value::ok(flags & libc::IFF_UP != 0),
            mac: a
                .and_then(|a| a.mac.clone())
                .map_or_else(Value::not_applicable, Value::ok),
            ipv4: Value::ok(a.map(|a| a.v4.clone()).unwrap_or_default()),
            ipv6: Value::ok(a.map(|a| a.v6.clone()).unwrap_or_default()),
            link_speed_bps: if baud > 0 {
                Value::ok(baud)
            } else {
                Value::unavailable()
            },
            rx_bytes: Value::ok(d.ifi_ibytes),
            tx_bytes: Value::ok(d.ifi_obytes),
            rx_packets: Value::ok(d.ifi_ipackets),
            tx_packets: Value::ok(d.ifi_opackets),
            name,
        })
    }

    fn fill_iflist(&mut self) -> Result<(), String> {
        let mut mib = [libc::CTL_NET, libc::PF_ROUTE, 0, 0, libc::NET_RT_IFLIST2, 0];
        for _ in 0..4 {
            let mut size: libc::size_t = 0;
            // SAFETY: size query with a null buffer; `mib` has 6 entries.
            let rc = unsafe {
                libc::sysctl(
                    mib.as_mut_ptr(),
                    6,
                    std::ptr::null_mut(),
                    &mut size,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if rc != 0 {
                return Err(format!("sysctl NET_RT_IFLIST2 size failed (errno {})", errno()));
            }
            let want = size + size / 8 + 1024;
            if want > MAX_BUF {
                return Err("interface list over the buffer cap".into());
            }
            self.buf.resize(want, 0);
            let mut len = want;
            // SAFETY: the buffer has `len` writable bytes; the kernel updates `len`.
            let rc = unsafe {
                libc::sysctl(
                    mib.as_mut_ptr(),
                    6,
                    self.buf.as_mut_ptr().cast::<c_void>(),
                    &mut len,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if rc == 0 {
                self.buf.truncate(len);
                return Ok(());
            }
            if errno() != libc::ENOMEM {
                return Err(format!("sysctl NET_RT_IFLIST2 failed (errno {})", errno()));
            }
        }
        Err("sysctl NET_RT_IFLIST2 kept growing".into())
    }
}

/// MAC and IP addresses per interface.
fn read_addrs() -> HashMap<String, Addrs> {
    let mut map: HashMap<String, Addrs> = HashMap::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `head` is a valid out pointer; the list is freed below.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return map;
    }
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: `cur` is a node of the list getifaddrs returned and not yet freed.
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;
        let (Some(name), false) = (super::sys::cstr_ptr(ifa.ifa_name), ifa.ifa_addr.is_null()) else {
            continue;
        };
        // SAFETY: `ifa_addr` is non-null and points to a sockaddr of at least its header.
        let family = i32::from(unsafe { (*ifa.ifa_addr).sa_family });
        let entry = map.entry(name).or_default();
        match family {
            libc::AF_LINK => {
                // SAFETY: AF_LINK addresses are sockaddr_dl; data follows the name.
                let dl = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_dl) };
                let (nlen, alen) = (usize::from(dl.sdl_nlen), usize::from(dl.sdl_alen));
                if alen > 0 && usize::from(dl.sdl_len) >= 8 + nlen + alen {
                    // SAFETY: sdl_len covers the name and address bytes starting at sdl_data.
                    let bytes =
                        unsafe { std::slice::from_raw_parts((dl.sdl_data.as_ptr() as *const u8).add(nlen), alen) };
                    entry.mac = Some(format_mac(bytes));
                }
            }
            libc::AF_INET => {
                // SAFETY: AF_INET addresses are sockaddr_in.
                let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                let ip = std::net::Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                entry.v4.push(ip.to_string());
            }
            libc::AF_INET6 => {
                // SAFETY: AF_INET6 addresses are sockaddr_in6.
                let sin6 = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
                let ip = std::net::Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                entry.v6.push(ip.to_string());
            }
            _ => {}
        }
    }
    // SAFETY: frees the list returned by getifaddrs exactly once.
    unsafe { libc::freeifaddrs(head) };
    map
}

#[link(name = "SystemConfiguration", kind = "framework")]
unsafe extern "C" {
    fn SCNetworkInterfaceCopyAll() -> CFArrayRef;
    fn SCNetworkInterfaceGetBSDName(interface: *const c_void) -> CFStringRef;
    fn SCNetworkInterfaceGetInterfaceType(interface: *const c_void) -> CFStringRef;
    fn SCNetworkInterfaceGetLocalizedDisplayName(interface: *const c_void) -> CFStringRef;
}

/// BSD name → (SC type, display name).
fn sc_interfaces() -> HashMap<String, ScEntry> {
    let mut map = HashMap::new();
    // SAFETY: returns an owned CFArray (or null); wrapped so it is released on drop.
    let arr = unsafe { SCNetworkInterfaceCopyAll() };
    if arr.is_null() {
        return map;
    }
    // SAFETY: non-null owned CF object (create rule).
    let owner = unsafe { CFType::wrap_under_create_rule(arr.cast()) };
    // SAFETY: `arr` is a live CFArray.
    let n = unsafe { CFArrayGetCount(arr) };
    let get = |r: CFStringRef| {
        // SAFETY: get-rule strings owned by the interface; retained by the wrapper.
        (!r.is_null()).then(|| unsafe { CFString::wrap_under_get_rule(r) }.to_string())
    };
    for i in 0..n {
        // SAFETY: `i` is in range; the element is an SCNetworkInterfaceRef owned by the array.
        let itf = unsafe { CFArrayGetValueAtIndex(arr, i) };
        // SAFETY: `itf` is a live SCNetworkInterfaceRef for the array's lifetime.
        let (bsd, kind, display) = unsafe {
            (
                get(SCNetworkInterfaceGetBSDName(itf)),
                get(SCNetworkInterfaceGetInterfaceType(itf)),
                get(SCNetworkInterfaceGetLocalizedDisplayName(itf)),
            )
        };
        if let (Some(bsd), Some(kind)) = (bsd, kind) {
            map.insert(
                bsd.clone(),
                ScEntry {
                    kind,
                    display: display.unwrap_or(bsd),
                },
            );
        }
    }
    drop(owner);
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(classify(IFT_LOOP, "lo0", None), NetKind::Loopback);
        assert_eq!(classify(IFT_ETHER, "en0", Some("IEEE80211")), NetKind::Wifi);
        assert_eq!(classify(IFT_ETHER, "en1", Some("Ethernet")), NetKind::Ethernet);
        assert_eq!(classify(IFT_ETHER, "en5", None), NetKind::Ethernet);
        assert_eq!(classify(IFT_ETHER, "awdl0", None), NetKind::Virtual);
        assert_eq!(classify(IFT_ETHER, "bridge0", Some("Bridge")), NetKind::Virtual);
        assert_eq!(classify(0x01, "utun3", None), NetKind::Virtual);
        assert_eq!(classify(IFT_GIF, "gif0", None), NetKind::Virtual);
        assert_eq!(classify(IFT_CELLULAR, "pdp_ip0", None), NetKind::Cellular);
        assert_eq!(classify(0x01, "xyz0", None), NetKind::Other);
    }

    #[test]
    fn mac_format() {
        assert_eq!(format_mac(&[0, 0x1b, 0xff, 0x0a, 1, 2]), "00:1b:ff:0a:01:02");
        assert_eq!(format_mac(&[]), "");
    }
}
