//! Whose an address is: a website's, or a device's on the user's own network (this computer included). A Yes for
//! websites never covers those, and a website's name can lead to one: so what counts is where a name leads, looked up
//! once, and the connection goes to exactly that (host/api/web.rs).

use std::ffi::{c_char, c_int, CString};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// what the host of an address stands for, before it's looked up
#[derive(Debug, PartialEq)]
pub enum Host {
    Site(String),
    /// a device here: its address, or "localhost"
    Device(String),
    /// a name only this network knows ("nas", "nas.local"): it's looked up before anyone is asked
    Here(String),
}

pub fn host(given: &str) -> Host {
    let h = given.trim_end_matches('.').to_ascii_lowercase();
    if let Some(ip) = literal(&h) {
        return device(ip).map_or_else(|| Host::Site(plain(ip).to_string()), Host::Device);
    }
    if h == "localhost" || h.ends_with(".localhost") {
        return Host::Device("localhost".into());
    }
    const HERE: [&str; 6] = [".local", ".lan", ".home", ".home.arpa", ".internal", ".intranet"];
    if !h.contains('.') || HERE.iter().any(|e| h.ends_with(e)) {
        return Host::Here(h);
    }
    Host::Site(h)
}

extern "C" {
    fn inet_aton(text: *const c_char, to: *mut libc::in_addr) -> c_int;
}

/// an address written as numbers, in every way the system reads one ("127.1", "0x7f000001", "[::1]")
fn literal(h: &str) -> Option<IpAddr> {
    if let Ok(ip) = h.trim_start_matches('[').trim_end_matches(']').parse() {
        return Some(ip);
    }
    let c = CString::new(h).ok()?;
    let mut a = libc::in_addr { s_addr: 0 };
    // (inet_aton reads what getaddrinfo reads as an address)
    (h.starts_with(|c: char| c.is_ascii_digit()) && unsafe { inet_aton(c.as_ptr(), &mut a) } == 1).then(|| IpAddr::V4(Ipv4Addr::from(u32::from_be(a.s_addr))))
}

/// an IPv4 address inside an IPv6 one is that (mapped, compatible, NAT64, 6to4)
fn plain(ip: IpAddr) -> IpAddr {
    let IpAddr::V6(v6) = ip else { return ip };
    let s = v6.segments();
    let v4 = |a: u16, b: u16| IpAddr::V4(Ipv4Addr::from((a as u32) << 16 | b as u32));
    match s {
        [0, 0, 0, 0, 0, 0xffff, a, b] => v4(a, b),
        [0, 0, 0, 0, 0, 0, a, b] if (a, b) != (0, 0) && (a, b) != (0, 1) => v4(a, b),
        [0x64, 0xff9b, 0, 0, 0, 0, a, b] => v4(a, b),
        [0x2002, a, b, ..] if local(v4(a, b)) => v4(a, b),
        _ => ip,
    }
}

fn local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            // (0.0.0.0 is this computer; 100.64/10: networks like Tailscale's)
            o[0] == 0 || a.is_loopback() || a.is_private() || a.is_link_local() || a.is_multicast() || a.is_broadcast() || (o[0] == 100 && o[1] & 0xc0 == 64)
        }
        IpAddr::V6(a) => a.is_loopback() || a.is_unspecified() || a.is_unique_local() || a.is_unicast_link_local() || a.is_multicast(),
    }
}

/// the device an address is, if it's one here: "localhost", or its address
pub fn device(ip: IpAddr) -> Option<String> {
    let ip = plain(ip);
    if ip.is_loopback() || ip.is_unspecified() {
        return Some("localhost".into());
    }
    if own(ip) {
        return Some("localhost".into());
    }
    (local(ip) || beside(ip)).then(|| ip.to_string())
}

/// a device as the prompt names it, with the name it was asked for by
pub fn shown(host: &str, device: &str) -> String {
    match device {
        "localhost" => format!("{host} (this computer)"),
        d if host.trim_start_matches('[').trim_end_matches(']') == d => format!("{d} (on your network)"),
        d => format!("{host} ({d}, on your network)"),
    }
}

/// this computer's addresses, each with how many bits of it are the network's
fn addresses() -> Vec<(IpAddr, u32)> {
    let mut out = vec![];
    unsafe {
        let mut first = std::ptr::null_mut();
        if libc::getifaddrs(&mut first) != 0 {
            return out;
        }
        let read = |a: *const libc::sockaddr| -> Option<IpAddr> {
            if a.is_null() {
                return None;
            }
            match (*a).sa_family as i32 {
                libc::AF_INET => Some(IpAddr::V4(Ipv4Addr::from(u32::from_be((*(a as *const libc::sockaddr_in)).sin_addr.s_addr)))),
                libc::AF_INET6 => Some(IpAddr::V6(Ipv6Addr::from((*(a as *const libc::sockaddr_in6)).sin6_addr.s6_addr))),
                _ => None,
            }
        };
        let mut at = first;
        while !at.is_null() {
            if let (Some(ip), Some(mask)) = (read((*at).ifa_addr), read((*at).ifa_netmask)) {
                let bits = match mask {
                    IpAddr::V4(m) => u32::from(m).count_ones(),
                    IpAddr::V6(m) => u128::from(m).count_ones(),
                };
                out.push((ip, bits));
            }
            at = (*at).ifa_next;
        }
        libc::freeifaddrs(first);
    }
    out
}

fn own(ip: IpAddr) -> bool {
    addresses().iter().any(|(a, _)| *a == ip)
}

/// on the same network as this computer, whatever its address looks like (at home, every device has a public IPv6 one)
fn beside(ip: IpAddr) -> bool {
    addresses().iter().any(|(a, bits)| same_net(*a, ip, *bits))
}

fn same_net(a: IpAddr, b: IpAddr, bits: u32) -> bool {
    match (a, b) {
        _ if bits == 0 => false,
        (IpAddr::V4(a), IpAddr::V4(b)) => (u32::from(a) ^ u32::from(b)).leading_zeros() >= bits,
        (IpAddr::V6(a), IpAddr::V6(b)) => (u128::from(a) ^ u128::from(b)).leading_zeros() >= bits,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        let site = |s: &str| Host::Site(s.into());
        let dev = |s: &str| Host::Device(s.into());
        assert_eq!(host("API.TVmaze.com."), site("api.tvmaze.com"));
        assert_eq!(host("8.8.8.8"), site("8.8.8.8"));
        for h in ["localhost", "x.localhost", "127.0.0.1", "127.1", "2130706433", "0x7f.1", "0177.0.0.1", "0.0.0.0", "0", "[::1]", "[::]", "[::ffff:127.0.0.1]", "[64:ff9b::7f00:1]", "[2002:7f00:1::]"] {
            assert_eq!(host(h), dev("localhost"), "{h}");
        }
        // (addresses no home network has here: documentation's stay sites, private ones are devices)
        for (h, d) in [("10.255.255.9", "10.255.255.9"), ("169.254.9.9", "169.254.9.9"), ("100.100.1.1", "100.100.1.1"), ("[fe80::9]", "fe80::9"), ("[fd12::9]", "fd12::9"), ("[::ffff:10.255.255.9]", "10.255.255.9"), ("0xaffff09", "10.255.255.9")] {
            assert_eq!(host(h), dev(d), "{h}");
        }
        for h in ["203.0.113.5", "172.32.0.1", "100.128.0.1", "[2001:db8::5]"] {
            assert!(matches!(host(h), Host::Site(_)), "{h}");
        }
        for h in ["nas", "nas.local", "Router.lan", "x.home.arpa"] {
            assert!(matches!(host(h), Host::Here(_)), "{h}");
        }
        assert_eq!(host("1.example.com"), site("1.example.com"));
    }

    #[test]
    fn networks() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert!(same_net(ip("203.0.113.5"), ip("203.0.113.77"), 24));
        assert!(!same_net(ip("203.0.113.5"), ip("203.0.114.77"), 24));
        assert!(same_net(ip("2001:db8:1:2::5"), ip("2001:db8:1:2:9::1"), 64));
        assert!(!same_net(ip("2001:db8:1:2::5"), ip("2001:db8:1:3::5"), 64));
        assert!(!same_net(ip("10.0.0.1"), ip("8.8.8.8"), 0));
        // this computer's own are "localhost"
        for (a, _) in addresses() {
            assert_eq!(device(a), Some("localhost".into()), "{a}");
        }
    }
}
