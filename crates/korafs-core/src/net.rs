use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// 严格拦截所有非公网 IP（覆盖 RFC 6890、CGNAT、IPv4-mapped、IPv4-compatible、NAT64、6to4、Teredo、ULA、链路本地与站点本地）
pub fn is_non_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_non_public_ipv4(v4),
        IpAddr::V6(v6) => is_non_public_ipv6(v6),
    }
}

fn is_non_public_ipv4(v4: Ipv4Addr) -> bool {
    let [a, b, c, _] = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_documentation()
        || a == 0                                        // 0.0.0.0/8 "This network"
        || (a == 100 && (64..=127).contains(&b))         // 100.64.0.0/10 Shared/CGNAT (RFC 6598)
        || (a == 192 && b == 0 && c == 0)                // 192.0.0.0/24 IETF Protocol Assignments
        || (a == 198 && (b == 18 || b == 19))            // 198.18.0.0/15 Benchmarking (RFC 2544)
        || a >= 240                                      // 240.0.0.0/4 Reserved & Future Use
}

fn is_non_public_ipv6(v6: Ipv6Addr) -> bool {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_non_public_ipv4(v4);
    }
    // Deprecated IPv4-compatible IPv6 (::x.x.x.x), excluding :: and ::1 which are caught below
    let segs = v6.segments();
    if segs[0..6] == [0, 0, 0, 0, 0, 0] && !(segs[6] == 0 && segs[7] <= 1) {
        let oct = v6.octets();
        let embedded = Ipv4Addr::new(oct[12], oct[13], oct[14], oct[15]);
        return is_non_public_ipv4(embedded);
    }
    // Well-known NAT64 prefix 64:ff9b::/96 (RFC 6052)
    if segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2..6] == [0, 0, 0, 0] {
        let oct = v6.octets();
        let embedded = Ipv4Addr::new(oct[12], oct[13], oct[14], oct[15]);
        return is_non_public_ipv4(embedded);
    }
    // Local-Use NAT64 64:ff9b:1::/48 (RFC 8215)
    if segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001 {
        return true;
    }
    // 6to4 2002::/16 (RFC 3056) — extract embedded IPv4
    if segs[0] == 0x2002 {
        let oct = v6.octets();
        let embedded = Ipv4Addr::new(oct[2], oct[3], oct[4], oct[5]);
        return is_non_public_ipv4(embedded);
    }
    // Teredo 2001::/32 (RFC 4380)
    if segs[0] == 0x2001 && segs[1] == 0x0000 {
        return true;
    }
    // Documentation 2001:db8::/32
    if segs[0] == 0x2001 && segs[1] == 0x0db8 {
        return true;
    }
    // Discard-Only 100::/64 (RFC 6666)
    if segs[0] == 0x0100 && segs[1..4] == [0, 0, 0] {
        return true;
    }
    v6.is_loopback()
        || v6.is_unspecified()
        || v6.is_multicast()
        || (segs[0] & 0xfe00) == 0xfc00 // Unique local fc00::/7
        || (segs[0] & 0xffc0) == 0xfe80 // Link local fe80::/10
        || (segs[0] & 0xffc0) == 0xfec0 // Deprecated site-local fec0::/10
}

pub fn is_forbidden_hostname(host: &str) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    h.is_empty()
        || h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".internal")
        || h.ends_with(".home.arpa")
        || h == "metadata"
        || h == "metadata.google.internal"
}

/// 校验 URL 字符串是否严格指向本机回环（http/https，禁止 userinfo 与非回环主机）
pub fn is_loopback_http_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let rest = if let Some(r) = trimmed.strip_prefix("http://") {
        r
    } else if let Some(r) = trimmed.strip_prefix("https://") {
        r
    } else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((inner, rest_after)) = bracketed.split_once(']') else {
            return false;
        };
        if !rest_after.is_empty() {
            let Some(port_str) = rest_after.strip_prefix(':') else {
                return false;
            };
            if port_str.is_empty() || port_str.parse::<u16>().is_err() {
                return false;
            }
        }
        inner
    } else if let Some((h_part, port_str)) = authority.split_once(':') {
        if port_str.is_empty() || port_str.parse::<u16>().is_err() {
            return false;
        }
        h_part
    } else {
        authority
    };
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if h == "localhost" {
        return true;
    }
    match h.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(IpAddr::V6(v6)) => v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
        Err(_) => false,
    }
}

/// 判断 TCP 对端 IP 是否属于受信任反代（默认仅信任本机回环，或显式配置的 IP / CIDR）
pub fn is_trusted_proxy_ip(peer_ip: IpAddr, configured: &[String]) -> bool {
    let norm = match peer_ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
        other => other,
    };
    if norm.is_loopback() {
        return true;
    }
    for entry in configured {
        let item = entry.trim();
        if item.is_empty() {
            continue;
        }
        if item == "*" {
            return true;
        }
        if let Some((net_str, bits_str)) = item.split_once('/') {
            let Ok(net_ip) = net_str.trim().parse::<IpAddr>() else {
                continue;
            };
            let Ok(prefix_len) = bits_str.trim().parse::<u8>() else {
                continue;
            };
            if ip_in_cidr(norm, net_ip, prefix_len) {
                return true;
            }
        } else if let Ok(exact) = item.parse::<IpAddr>() {
            let exact_norm = match exact {
                IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
                other => other,
            };
            if norm == exact_norm {
                return true;
            }
        }
    }
    false
}

fn ip_in_cidr(ip: IpAddr, net: IpAddr, prefix_len: u8) -> bool {
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(b)) if prefix_len <= 32 => {
            let mask = if prefix_len == 0 { 0u32 } else { u32::MAX << (32 - prefix_len) };
            (u32::from(a) & mask) == (u32::from(b) & mask)
        }
        (IpAddr::V6(a), IpAddr::V6(b)) if prefix_len <= 128 => {
            let mask = if prefix_len == 0 { 0u128 } else { u128::MAX << (128 - prefix_len) };
            (u128::from(a) & mask) == (u128::from(b) & mask)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_public_ip_blocks_extended_ipv4_and_ipv6_ranges() {
        for bad in [
            "0.0.0.1",
            "127.0.0.1",
            "10.0.0.1",
            "100.64.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.0.0.1",
            "192.0.2.1",
            "192.168.1.1",
            "198.18.0.1",
            "240.0.0.1",
            "::1",
            "::",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::127.0.0.1",
            "64:ff9b::127.0.0.1",
            "64:ff9b::169.254.169.254",
            "64:ff9b:1::1",
            "2002:7f00:0001::1",
            "2001::1",
            "2001:db8::1",
            "100::1",
            "fc00::1",
            "fe80::1",
            "fec0::1",
        ] {
            let ip: IpAddr = bad.parse().unwrap();
            assert!(is_non_public_ip(ip), "expected non-public: {bad}");
        }
        for good in ["1.1.1.1", "8.8.8.8", "93.184.216.34", "2606:4700:4700::1111", "64:ff9b::1.1.1.1"] {
            let ip: IpAddr = good.parse().unwrap();
            assert!(!is_non_public_ip(ip), "expected public: {good}");
        }
    }

    #[test]
    fn loopback_and_trusted_proxy_checks() {
        assert!(is_loopback_http_url("http://127.0.0.1:7070"));
        assert!(is_loopback_http_url("http://[::1]:7070/webman/"));
        assert!(is_loopback_http_url("https://localhost:8443"));
        assert!(!is_loopback_http_url("http://169.254.169.254/latest/meta-data/"));
        assert!(!is_loopback_http_url("http://127.0.0.1@evil.com/"));
        assert!(!is_loopback_http_url("file:///etc/passwd"));

        assert!(is_trusted_proxy_ip("127.0.0.1".parse().unwrap(), &[]));
        assert!(is_trusted_proxy_ip("::ffff:127.0.0.1".parse().unwrap(), &[]));
        assert!(!is_trusted_proxy_ip("203.0.113.5".parse().unwrap(), &[]));
        assert!(is_trusted_proxy_ip("172.18.0.2".parse().unwrap(), &["172.16.0.0/12".into()]));
    }
}
