//! Probe target rules shared by the backend and Agent.
use std::net::IpAddr;

pub fn valid_probe_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 50 || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    let labels = host.split('.').collect::<Vec<_>>();
    let ipv4_like = labels.len() == 4
        && labels
            .iter()
            .all(|label| !label.is_empty() && label.chars().all(|c| c.is_ascii_digit()));
    if ipv4_like {
        return host
            .parse()
            .is_ok_and(|address| is_public_probe_ip(IpAddr::V4(address)));
    }
    let lower = host.to_ascii_lowercase();
    if labels.len() < 2
        || ["local", "localhost", "internal", "lan", "localdomain"]
            .iter()
            .any(|suffix| lower == *suffix || lower.ends_with(&format!(".{suffix}")))
        || lower == "home.arpa"
        || lower.ends_with(".home.arpa")
    {
        return false;
    }
    labels.iter().all(|label| {
        !label.is_empty()
            && label
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '-')
            && label
                .chars()
                .next()
                .is_some_and(|character| character.is_ascii_alphanumeric())
            && label
                .chars()
                .last()
                .is_some_and(|character| character.is_ascii_alphanumeric())
    })
}

pub fn is_public_probe_ip(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            let [a, b, c, _] = address.octets();
            !(a == 0
                || a == 10
                || a == 127
                || (a == 100 && (64..=127).contains(&b))
                || (a == 169 && b == 254)
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 192 && b == 0 && c == 2)
                || (a == 192 && b == 168)
                || (a == 198 && (b == 18 || b == 19))
                || (a == 198 && b == 51 && c == 100)
                || (a == 203 && b == 0 && c == 113)
                || a >= 224)
        }
        IpAddr::V6(address) => {
            if let Some(mapped) = address.to_ipv4_mapped() {
                return is_public_probe_ip(IpAddr::V4(mapped));
            }
            let segments = address.segments();
            // Global unicast (2000::/3) minus special-use allocations (documentation,
            // Teredo, benchmarking, ORCHID/ORCHIDv2, and 6to4 which embeds arbitrary IPv4).
            let global_unicast = segments[0] & 0xe000 == 0x2000;
            let special_use = (segments[0] == 0x2001
                && (segments[1] == 0x0db8
                    || segments[1] == 0x0000
                    || (segments[1] == 0x0002 && segments[2] == 0x0000)
                    || (segments[1] & 0xfff0) == 0x0010
                    || (segments[1] & 0xfff0) == 0x0020))
                || segments[0] == 0x2002;
            global_unicast && !special_use
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_and_agent_share_target_restrictions() {
        for target in [
            "100.64.0.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "router.home.arpa",
            "10.0.0.1",
            "router.local",
            "[::1]",
        ] {
            assert!(!valid_probe_host(target), "{target}");
        }
        assert!(!valid_probe_host(&format!(
            "{}.example.com",
            "a".repeat(39)
        )));
        for target in ["example.com", "www.Example.COM", "1.1.1.1", "8.8.8.8"] {
            assert!(valid_probe_host(target), "{target}");
        }
        for special_v6 in [
            "2001:db8::1",
            "2001::1",
            "2001:2::1",
            "2001:10::1",
            "2001:20::1",
            "2002:7f00:1::1",
            "::ffff:127.0.0.1",
            "fe80::1",
        ] {
            let ip: IpAddr = special_v6.parse().unwrap();
            assert!(!is_public_probe_ip(ip), "{special_v6} should not be public");
        }
        assert!(is_public_probe_ip("2606:4700:4700::1111".parse().unwrap()));
    }
}
