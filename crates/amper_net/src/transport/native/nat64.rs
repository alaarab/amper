//! Reaches a server given as an IPv4 literal from a network that carries only IPv6, as some
//! phone carriers run. A gateway there (NAT64) forwards an IPv6 address with the IPv4 one
//! inside it. A name gets such an address from the network's resolver. A literal never meets
//! the resolver, so its address is built here from the prefix the resolver shows for
//! `ipv4only.arpa` (RFC 7050, RFC 6052).
use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
};
use tokio::net::lookup_host;

/// The well-known name with two fixed IPv4 addresses and no IPv6 one of its own.
const IPV4_ONLY: &str = "ipv4only.arpa";
/// The prefix lengths RFC 6052 allows, in bits.
const PREFIXES: [usize; 6] = [32, 40, 48, 56, 64, 96];

/// The addresses to dial for `host`: what the resolver says, or for an IPv4 literal this
/// network has no route to, the gateway's addresses for it.
pub(super) async fn lookup(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    let gateway = through_gateway(host, port).await;
    if !gateway.is_empty() {
        return Ok(gateway);
    }
    #[cfg(test)]
    if let Some(addresses) = tests::named(host, port) {
        return Ok(in_turn(addresses));
    }
    Ok(in_turn(lookup_host((host, port)).await?.collect()))
}

/// IPv6 and IPv4 addresses in turn, each in the resolver's order, so that several addresses of a
/// family that leads nowhere do not come before the first of the other.
fn in_turn(addresses: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let Some(first) = addresses.first().map(SocketAddr::is_ipv6) else {
        return addresses;
    };
    let (same, other): (Vec<_>, Vec<_>) = addresses
        .into_iter()
        .partition(|address| address.is_ipv6() == first);
    let (mut same, mut other) = (same.into_iter(), other.into_iter());
    let mut turns = Vec::with_capacity(same.len() + other.len());
    while same.len() + other.len() > 0 {
        turns.extend(same.next());
        turns.extend(other.next());
    }
    turns
}

/// The gateway's addresses for `host`. Empty for anything but an IPv4 literal, on every
/// network with a route to it, and where no gateway is found.
pub(super) async fn through_gateway(host: &str, port: u16) -> Vec<SocketAddr> {
    let Ok(ip) = host.parse::<Ipv4Addr>() else {
        return Vec::new();
    };
    #[cfg(test)]
    if let Some(answers) = tests::gateway_for(ip) {
        let found = synthesize(ip, |to| to.is_ipv6(), async { Ok(answers) }).await;
        return found.into_iter().map(|ip| (ip, port).into()).collect();
    }
    let answers = async {
        let all = lookup_host((IPV4_ONLY, port)).await?;
        Ok(all
            .filter_map(|address| match address.ip() {
                IpAddr::V6(ip) => Some(ip),
                IpAddr::V4(_) => None,
            })
            .collect())
    };
    let found = synthesize(ip, has_route, answers).await;
    found.into_iter().map(|ip| (ip, port).into()).collect()
}

/// `answers` is awaited only on a network that has IPv6 and no route to `ip`.
async fn synthesize(
    ip: Ipv4Addr,
    has_route: impl Fn(IpAddr) -> bool,
    answers: impl Future<Output = io::Result<Vec<Ipv6Addr>>>,
) -> Vec<Ipv6Addr> {
    // Any global IPv6 address shows whether the network has IPv6; this is the usual gateway's.
    let global = Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, 0, 1);
    if has_route(ip.into()) || !has_route(global.into()) {
        return Vec::new();
    }
    let mut found = Vec::new();
    for answer in answers.await.unwrap_or_default() {
        if let Some(address) = embed(answer, ip)
            && !found.contains(&address)
        {
            found.push(address);
        }
    }
    found
}

/// Whether this device has a route to `to`. Connecting a UDP socket sends nothing.
fn has_route(to: IpAddr) -> bool {
    let any: IpAddr = match to {
        IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let from = UdpSocket::bind((any, 0)).and_then(|socket| {
        socket.connect((to, 9))?;
        socket.local_addr()
    });
    match (from.map(|from| from.ip()), to) {
        // An address the device gave itself for want of a DHCP server reaches only its own link.
        (Ok(IpAddr::V4(from)), IpAddr::V4(to)) => !from.is_link_local() || to.is_link_local(),
        (from, _) => from.is_ok(),
    }
}

/// Where an address behind a prefix of `length` bits holds its IPv4 bytes. Byte 8 is reserved.
fn slots(length: usize) -> [usize; 4] {
    let first = length / 8;
    std::array::from_fn(|i| {
        let at = first + i;
        if first <= 8 && at >= 8 { at + 1 } else { at }
    })
}

/// `ip` behind the prefix of `answer`, an address of [IPV4_ONLY]. `None` if `answer` does not
/// hold that name's IPv4 address in exactly one of the places it may be.
fn embed(answer: Ipv6Addr, ip: Ipv4Addr) -> Option<Ipv6Addr> {
    let mut bytes = answer.octets();
    let mut places = PREFIXES
        .into_iter()
        .map(slots)
        .filter(|at| matches!(at.map(|at| bytes[at]), [192, 0, 0, 170 | 171]));
    let place = places.next()?;
    if places.next().is_some() {
        return None;
    }
    for (at, byte) in place.into_iter().zip(ip.octets()) {
        bytes[at] = byte;
    }
    Some(bytes.into())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::{collections::BTreeMap, sync::Mutex};

    /// IPv4 literals the tests cannot reach, with what the resolver says for [IPV4_ONLY].
    static GATEWAYS: Mutex<BTreeMap<Ipv4Addr, Vec<Ipv6Addr>>> = Mutex::new(BTreeMap::new());

    pub(super) fn gateway_for(ip: Ipv4Addr) -> Option<Vec<Ipv6Addr>> {
        GATEWAYS.lock().unwrap().get(&ip).cloned()
    }

    /// Leaves `ip` without an IPv4 route, on a network whose resolver gives these answers.
    pub(in super::super) fn behind_gateway(ip: Ipv4Addr, answers: Vec<Ipv6Addr>) {
        GATEWAYS.lock().unwrap().insert(ip, answers);
    }

    /// What the resolver says for a name and port, where a test decides it.
    static NAMES: Mutex<BTreeMap<(String, u16), Vec<SocketAddr>>> = Mutex::new(BTreeMap::new());

    pub(super) fn named(host: &str, port: u16) -> Option<Vec<SocketAddr>> {
        NAMES.lock().unwrap().get(&(host.to_owned(), port)).cloned()
    }

    /// Gives `localhost` these addresses under a port of its own, since tests that run side by side
    /// can have the same one for TCP and UDP. Returns the authority to dial.
    pub(in super::super) fn localhost_at(addresses: Vec<SocketAddr>) -> String {
        let mut names = NAMES.lock().unwrap();
        let port = u16::try_from(names.len() + 1).unwrap();
        names.insert(("localhost".to_owned(), port), addresses);
        format!("localhost:{port}")
    }

    #[test]
    fn the_families_are_dialled_in_turn() {
        let at = |text: &str| text.parse::<SocketAddr>().unwrap();
        let [a, b, c] = ["[2001:db8::1]:1", "[2001:db8::2]:1", "[2001:db8::3]:1"].map(at);
        let [x, y] = ["192.0.2.1:1", "192.0.2.2:1"].map(at);
        assert_eq!(in_turn(vec![a, b, c, x, y]), [a, x, b, y, c]);
        assert_eq!(in_turn(vec![x, a, b]), [x, a, b]);
        assert_eq!(in_turn(vec![y, x]), [y, x]);
        assert!(in_turn(Vec::new()).is_empty());
    }

    fn v6(text: &str) -> Ipv6Addr {
        text.parse().unwrap()
    }

    /// The table in RFC 6052, section 2.4.
    #[test]
    fn a_literal_goes_behind_a_prefix_of_every_length() {
        let ip = Ipv4Addr::new(192, 0, 2, 33);
        for (answer, expected) in [
            ("2001:db8:c000:aa::", "2001:db8:c000:221::"),
            ("2001:db8:1c0:0:aa::", "2001:db8:1c0:2:21::"),
            ("2001:db8:122:c000:0:aa00::", "2001:db8:122:c000:2:2100::"),
            ("2001:db8:122:3c0:0:aa::", "2001:db8:122:3c0:0:221::"),
            (
                "2001:db8:122:344:c0:0:aa00:0",
                "2001:db8:122:344:c0:2:2100:0",
            ),
            ("2001:db8:122:344::c000:aa", "2001:db8:122:344::c000:221"),
            ("64:ff9b::c000:ab", "64:ff9b::c000:221"),
        ] {
            assert_eq!(embed(v6(answer), ip), Some(v6(expected)), "{answer}");
        }
        assert_eq!(embed(v6("2001:db8::1"), ip), None, "no known address");
        assert_eq!(
            embed(v6("2001:db8:c000:aa::c000:aa"), ip),
            None,
            "two places it could be"
        );
    }

    #[tokio::test]
    async fn the_resolver_is_asked_only_on_ipv6_without_a_route_to_the_literal() {
        let ip = Ipv4Addr::new(192, 0, 2, 7);
        let never = || async { panic!("asked the resolver") };
        assert!(synthesize(ip, |_| true, never()).await.is_empty());
        assert!(synthesize(ip, |_| false, never()).await.is_empty());

        let answers = vec![v6("64:ff9b::c000:aa"), v6("64:ff9b::c000:ab")];
        assert_eq!(
            synthesize(ip, |to| to.is_ipv6(), async { Ok(answers) }).await,
            [v6("64:ff9b::c000:207")],
            "both answers name one gateway"
        );
        let failed = async { Err(io::ErrorKind::NotFound.into()) };
        assert!(
            synthesize(ip, |to| to.is_ipv6(), failed).await.is_empty(),
            "a network without a gateway keeps the literal"
        );
    }

    #[tokio::test]
    async fn an_address_in_reach_is_dialled_as_given() {
        assert!(has_route(Ipv4Addr::LOCALHOST.into()));
        for host in ["127.0.0.1", "::1"] {
            let ip: IpAddr = host.parse().unwrap();
            assert_eq!(lookup(host, 7).await.unwrap(), [(ip, 7).into()]);
        }
    }
}
