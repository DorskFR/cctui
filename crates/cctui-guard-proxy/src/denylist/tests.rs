//! Every case of the built-in deny set, against a table of the ranges written from the RFCs.

use super::*;

/// Never reachable, whatever is configured.
const NEVER: [(u32, u32); 1] = [(v4(169, 254), 16)];
/// Internal: reachable only with the opt-out.
const INTERNAL: [(u32, u32); 7] = [
    (v4(127, 0), 8),
    (v4(10, 0), 8),
    (v4(172, 16), 12),
    (v4(192, 168), 16),
    (v4(100, 64), 10),
    (0, 32),
    (u32::MAX, 32),
];

const fn v4(a: u32, b: u32) -> u32 {
    a << 24 | b << 16
}

fn within(ip: u32, ranges: &[(u32, u32)]) -> bool {
    ranges.iter().any(|(net, bits)| ip >> (32 - bits) == net >> (32 - bits))
}

/// Every /16 of IPv4 (one address, more in the first and last), as itself and in each IPv6 form
/// that carries an IPv4 address: the answer is that of the IPv4 address.
#[test]
fn an_ipv4_target_is_judged_the_same_in_every_disguise() {
    let mut cases = 0;
    for high in 0..=0xffff_u32 {
        let edge = matches!(high, 0 | 0xffff);
        for low in [1, 0, 0xa9fe, 0xffff].into_iter().take(if edge { 4 } else { 1 }) {
            let ip = high << 16 | low;
            let wide = u128::from(ip);
            let forms = [
                IpAddr::from(ip.to_be_bytes()),
                IpAddr::from((0xffff_u128 << 32 | wide).to_be_bytes()),
                IpAddr::from((0x0064_ff9b_u128 << 96 | wide).to_be_bytes()),
                IpAddr::from((0x2002_u128 << 112 | wide << 80 | 1).to_be_bytes()),
                IpAddr::from(wide.to_be_bytes()),
            ];
            // `::` and `::1` are IPv6's own unspecified and loopback.
            for form in forms.into_iter().take(if ip > 1 { 5 } else { 4 }) {
                cases += 2;
                let never = within(ip, &NEVER);
                assert_eq!(ip_is_denied(form, true), never, "{form} with the opt-out");
                assert_eq!(ip_is_denied(form, false), never || within(ip, &INTERNAL), "{form}");
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Every first group of IPv6, with the second group AWS uses for its metadata and its neighbours.
#[test]
fn an_ipv6_target_is_judged_by_its_range() {
    let mut cases = 0;
    for first in 0..=0xffff_u16 {
        for second in [0x0ec1, 0x0ec2, 0x0ec3] {
            if first == 0x2002 {
                continue; // carries an IPv4 address, see above
            }
            cases += 2;
            let ip = IpAddr::from([first, second, 0, 0, 0, 0, 0, 0x254]);
            let link_local = (0xfe80..=0xfebf).contains(&first);
            let never = link_local || (first, second) == (0xfd00, 0x0ec2);
            let internal = (0xfc00..=0xfdff).contains(&first);
            assert_eq!(ip_is_denied(ip, true), never, "{ip} with the opt-out");
            assert_eq!(ip_is_denied(ip, false), never || internal, "{ip}");
        }
    }
    for own in ["::", "::1"] {
        let ip = own.parse().unwrap();
        assert!(ip_is_denied(ip, false) && !ip_is_denied(ip, true), "{own}");
    }
    // A neighbour of the NAT64 prefix carries nothing.
    for near in ["64:ff9b:0:1::a00:1", "64:ff9a::a00:1", "65:ff9b::a00:1"] {
        assert!(!ip_is_denied(near.parse().unwrap(), false), "{near}");
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

#[test]
fn a_host_is_denied_by_address_by_name_or_by_configuration() {
    let extra = ["vault.internal".to_owned()];
    for (host, plain, opted_out) in [
        ("169.254.169.254", true, true),
        ("[fd00:ec2::254]", true, true),
        ("10.0.0.1", true, false),
        ("[::1]", true, false),
        ("140.82.121.4", false, false),
        ("METADATA.google.internal", true, true),
        ("metadata", true, true),
        ("Vault.Internal", true, true),
        ("a.vault.internal", false, false),
        ("api.github.com", false, false),
        ("", false, false),
    ] {
        assert_eq!(host_is_denied_with(host, &extra, false), plain, "{host}");
        assert_eq!(host_is_denied_with(host, &extra, true), opted_out, "{host}");
    }
    assert!(!host_is_denied_with("vault.internal", &[], false));
}
