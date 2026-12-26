//! Which addresses the driver, and the browser behind it, may reach.
//!
//! One rule set serves three callers: the check of the requested address before anything
//! starts, the proxy every connection of the browser goes through, and the check of each
//! request the page makes. An address is allowed when it is public; loopback is allowed only
//! under `TIDED_ALLOW_LOOPBACK=1`, which exists for tests.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};

/// Why an address is not reached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Denied {
    /// The text is no web address this driver reads.
    Malformed(String),
    /// The guard refuses the address or the name.
    Blocked(String),
    /// The name has no address.
    NoAddress(String),
}

impl Denied {
    pub fn text(&self) -> &str {
        match self {
            Denied::Malformed(t) | Denied::Blocked(t) | Denied::NoAddress(t) => t,
        }
    }
}

/// The rule set in force for one fetch.
#[derive(Clone, Copy, Debug, Default)]
pub struct Policy {
    pub allow_loopback: bool,
}

impl Policy {
    pub fn from_env() -> Policy {
        Policy {
            allow_loopback: std::env::var("TIDED_ALLOW_LOOPBACK")
                .map(|v| v == "1")
                .unwrap_or(false),
        }
    }
}

fn check_v4(ip: Ipv4Addr, policy: Policy) -> Result<(), String> {
    let o = ip.octets();
    if o[0] == 127 {
        return if policy.allow_loopback {
            Ok(())
        } else {
            Err(format!("{ip} is a loopback address"))
        };
    }
    let private =
        o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168);
    let shared = o[0] == 100 && (64..=127).contains(&o[1]); // carrier-grade NAT
    let link_local = o[0] == 169 && o[1] == 254; // holds the cloud metadata address
    let special = o[0] == 0
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // protocol assignments
        || (o[0] == 192 && o[1] == 0 && o[2] == 2) // documentation
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // benchmarking
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
        || o[0] >= 224; // multicast, reserved, broadcast
    if private || shared || link_local || special {
        return Err(format!("{ip} is a private, link-local or reserved address"));
    }
    Ok(())
}

fn check_v6(ip: Ipv6Addr, policy: Policy) -> Result<(), String> {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return check_v4(v4, policy);
    }
    if ip.is_loopback() {
        return if policy.allow_loopback {
            Ok(())
        } else {
            Err(format!("{ip} is a loopback address"))
        };
    }
    let s = ip.segments();
    let o = ip.octets();
    let embedded = |a: u8, b: u8, c: u8, d: u8| {
        check_v4(Ipv4Addr::new(a, b, c, d), policy).map_err(|e| format!("{ip} carries {e}"))
    };
    if s[0] == 0x64 && s[1] == 0xff9b && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0 {
        return embedded(o[12], o[13], o[14], o[15]); // NAT64
    }
    let refused = Err(format!("{ip} is a private, link-local or reserved address"));
    // Public addresses are handed out of 2000::/3 and nowhere else. What lies outside it is
    // unspecified, an IPv4 form that is not the mapped one, local to a link, a site or a
    // network, multicast, or not assigned at all.
    if (s[0] & 0xe000) != 0x2000 {
        return refused;
    }
    if s[0] == 0x2002 {
        return embedded(o[2], o[3], o[4], o[5]); // 6to4
    }
    // Inside it, what the registry sets aside: 2001::/23 for protocols (Teredo, benchmarking,
    // ORCHID), and the two documentation ranges.
    let set_aside = (s[0] == 0x2001 && s[1] < 0x0200)
        || (s[0] == 0x2001 && s[1] == 0x0db8)
        || (s[0] == 0x3fff && s[1] < 0x1000);
    if set_aside {
        return refused;
    }
    Ok(())
}

/// Says whether one address may be reached.
pub fn check_ip(ip: IpAddr, policy: Policy) -> Result<(), String> {
    match ip {
        IpAddr::V4(v4) => check_v4(v4, policy),
        IpAddr::V6(v6) => check_v6(v6, policy),
    }
}

/// Names that are local by convention are refused before any lookup: what they resolve to is the
/// business of the network the driver happens to run in.
fn check_name(host: &str, policy: Policy) -> Result<(), String> {
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    if name.is_empty() {
        return Err("the address has no host".into());
    }
    if name == "localhost" || name.ends_with(".localhost") {
        return if policy.allow_loopback {
            Ok(())
        } else {
            Err(format!("{host} is a loopback name"))
        };
    }
    for suffix in [".internal", ".local", ".localdomain", ".home.arpa", ".lan"] {
        if name.ends_with(suffix) || name == suffix[1..] {
            return Err(format!("{host} is a name of the local network"));
        }
    }
    if !name.contains('.') {
        // A name of one label is completed by the search list of whatever network this is.
        return Err(format!(
            "{host} is a name of one label, which only the local network can answer"
        ));
    }
    Ok(())
}

/// Resolves a host and returns its addresses when every one of them may be reached. A name with
/// one refused address is refused whole: a name that answers with a public and a private address
/// is how a page reaches the private one.
pub fn resolve(host: &str, port: u16, policy: Policy) -> Result<Vec<SocketAddr>, Denied> {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        check_ip(ip, policy).map_err(Denied::Blocked)?;
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    check_name(bare, policy).map_err(Denied::Blocked)?;
    let found: Vec<SocketAddr> = (bare, port)
        .to_socket_addrs()
        .map_err(|e| Denied::NoAddress(format!("{host} does not resolve: {e}")))?
        .collect();
    if found.is_empty() {
        return Err(Denied::NoAddress(format!("{host} resolves to no address")));
    }
    for addr in &found {
        check_ip(addr.ip(), policy).map_err(|e| {
            Denied::Blocked(format!(
                "{host} resolves to an address that is refused: {e}"
            ))
        })?;
    }
    Ok(found)
}

/// Checks the form of an address without a lookup: scheme, credentials, host and, for a host
/// written as an address, its range.
pub fn check_form(raw: &str, policy: Policy) -> Result<url::Url, Denied> {
    let parsed = url::Url::parse(raw.trim())
        .map_err(|e| Denied::Malformed(format!("{raw}: not a URL ({e})")))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(Denied::Malformed(format!(
            "{raw}: scheme {} is not http or https",
            parsed.scheme()
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(Denied::Malformed(format!(
            "{}: an address with credentials is not read",
            parsed.host_str().unwrap_or("")
        )));
    }
    match parsed.host() {
        None => return Err(Denied::Malformed(format!("{raw}: the address has no host"))),
        Some(url::Host::Ipv4(ip)) => check_ip(IpAddr::V4(ip), policy).map_err(Denied::Blocked)?,
        Some(url::Host::Ipv6(ip)) => check_ip(IpAddr::V6(ip), policy).map_err(Denied::Blocked)?,
        Some(url::Host::Domain(name)) => check_name(name, policy).map_err(Denied::Blocked)?,
    }
    Ok(parsed)
}

/// Checks an address in full: its form, and every address its host resolves to.
pub fn check_url(raw: &str, policy: Policy) -> Result<url::Url, Denied> {
    let parsed = check_form(raw, policy)?;
    let host = parsed.host_str().unwrap_or_default().to_string();
    let port = parsed.port_or_known_default().unwrap_or(80);
    resolve(&host, port, policy)?;
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(ip: &str) -> bool {
        check_ip(ip.parse().unwrap(), Policy::default()).is_err()
    }

    #[test]
    fn public_addresses_pass_and_local_ones_do_not() {
        for ip in [
            "93.184.216.34",
            "1.1.1.1",
            "2606:4700:4700::1111",
            "2a00:1450:4001:81b::200e",
            "172.15.0.1",
            "172.32.0.1",
            "100.63.0.1",
            "100.128.0.1",
        ] {
            assert!(!refused(ip), "{ip} was refused");
        }
        for ip in [
            "127.0.0.1",
            "127.8.9.1",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.127.255.255",
            "0.0.0.0",
            "0.1.2.3",
            "192.0.0.1",
            "192.0.2.1",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.7",
            "203.0.113.7",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "::ffff:10.0.0.1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::10.0.0.1",
            "64:ff9b::a00:1",
            "64:ff9b::7f00:1",
            "64:ff9b:1::1",
            "2002:a00:1::1",
            "2002:7f00:1::1",
            "2002:c0a8:101::",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "2001:0:4136:e378:8000:63bf:3fff:fdd2",
            "2001:db8::1",
            "100::1",
            // An IPv4 address in the translated form, which is not the mapped one.
            "::ffff:0:7f00:1",
            "::ffff:0:a9fe:a9fe",
            // Benchmarking, the two ORCHID ranges, the newer documentation range.
            "2001:2::1",
            "2001:10::1",
            "2001:20::1",
            "3fff::1",
            // Segment identifiers, the dummy prefix, and space nobody has been given.
            "5f00::1",
            "100:0:0:1::1",
            "::1:0:0:1",
            "4000::1",
            "e000::1",
        ] {
            assert!(refused(ip), "{ip} was allowed");
        }
        // The edges of what is set aside inside the public range.
        for ip in [
            "2001:200::1",
            "2001:4860:4860::8888",
            "3fff:1000::1",
            "2000::1",
            "3ffe::1",
        ] {
            assert!(!refused(ip), "{ip} was refused");
        }
        // The public address behind a translation prefix stays public.
        assert!(!refused("64:ff9b::5db8:d822"));
        assert!(!refused("2002:5db8:d822::1"));
    }

    #[test]
    fn loopback_is_for_tests_only() {
        let test = Policy {
            allow_loopback: true,
        };
        for ip in ["127.0.0.1", "::1", "::ffff:127.0.0.1"] {
            assert!(check_ip(ip.parse().unwrap(), test).is_ok(), "{ip}");
        }
        assert!(check_ip("10.0.0.1".parse().unwrap(), test).is_err());
        assert!(check_ip("169.254.169.254".parse().unwrap(), test).is_err());
        assert!(resolve("localhost", 80, Policy::default()).is_err());
        assert!(check_url("http://127.0.0.1:8080/x", test).is_ok());
        assert!(check_url("http://127.0.0.1:8080/x", Policy::default()).is_err());
    }

    #[test]
    fn the_form_of_an_address_is_checked_before_any_lookup() {
        let p = Policy::default();
        for raw in [
            "ftp://example.org/a",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,x",
            "http://user:pw@example.org/",
            "http://user@example.org/",
            "http://10.0.0.1/",
            "http://[::1]/",
            "http://[fd00::1]/",
            "http://169.254.169.254/latest/meta-data/",
            "http://2130706433/",
            "http://0x7f.1/",
            "http://017700000001/",
            "http://localhost/",
            "http://a.localhost/",
            "http://metadata.google.internal/",
            "http://printer.local/",
            "http://nas.lan/",
            "http://router.home.arpa/",
            "http://box.localdomain/",
            "http:///nohost",
            "http://intranet/",
            "not a url",
        ] {
            assert!(check_form(raw, p).is_err(), "{raw} passed");
        }
        for raw in [
            "https://example.org/a?b=1",
            "http://example.org:8080/",
            "https://xn--bcher-kva.example/",
        ] {
            assert!(check_form(raw, p).is_ok(), "{raw} was refused");
        }
        // The kind of refusal is told apart without reading its text.
        assert!(matches!(
            check_form("ftp://example.org/a", p),
            Err(Denied::Malformed(_))
        ));
        assert!(matches!(
            check_form("http://user@example.org/", p),
            Err(Denied::Malformed(_))
        ));
        assert!(matches!(
            check_form("http://10.0.0.1/", p),
            Err(Denied::Blocked(_))
        ));
        assert!(matches!(
            check_form("http://printer.local/", p),
            Err(Denied::Blocked(_))
        ));
        assert!(matches!(
            resolve("10.0.0.1", 80, p),
            Err(Denied::Blocked(_))
        ));
        assert!(matches!(
            resolve("no-such-host.invalid", 80, p),
            Err(Denied::NoAddress(_))
        ));
    }
}
