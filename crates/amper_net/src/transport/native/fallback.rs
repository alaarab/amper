//! A second host for a game's server, dialled when the first gives no answer.
use super::{CHOICE_TTL, Instant};
use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex},
};

struct Fallback {
    host: String,
    /// Until then the fallback is dialled first: it answered when the host did not.
    first_until: Option<Instant>,
}

static HOSTS: LazyLock<Mutex<BTreeMap<String, Fallback>>> = LazyLock::new(Mutex::default);

/// Names a second host that serves the same game as `host`, for every native connection and
/// download this process makes from now on. It is dialled on the same port when `host` cannot
/// be resolved or does not answer, and then tried first for the next few minutes. A server
/// that answers, even to refuse, is final.
///
/// Both hosts must present the certificate the caller pins or, without a pin, one its own name
/// verifies against. A pinned certificate that names only `fallback` is also accepted from
/// `host`, so a server can gain a name before its certificate is renewed.
///
/// Both are bare hosts without a port. Write an IPv6 literal in brackets. Call this once at
/// startup; a second call for the same host replaces the first.
///
/// ```
/// amper_net::transport::set_fallback_host("play.example.com", "192.0.2.7");
/// ```
pub fn set_fallback_host(host: &str, fallback: &str) {
    HOSTS.lock().expect("fallback hosts poisoned").insert(
        host.to_ascii_lowercase(),
        Fallback {
            host: fallback.to_owned(),
            first_until: None,
        },
    );
}

fn split(authority: &str) -> (&str, &str) {
    match authority.rfind(':') {
        // The last colon of a bracketed IPv6 literal without a port is inside the brackets.
        Some(colon) if !authority[colon..].contains(']') => authority.split_at(colon),
        _ => (authority, ""),
    }
}

/// The authorities to dial for `authority`, in order: one, or two with a fallback.
pub(super) fn authorities(authority: &str) -> Vec<String> {
    let (host, port) = split(authority);
    let hosts = HOSTS.lock().expect("fallback hosts poisoned");
    let mut all = vec![authority.to_owned()];
    if let Some(fallback) = hosts.get(&host.to_ascii_lowercase()) {
        let second = format!("{}{port}", fallback.host);
        // An agent's game may reach this PC only, whichever way the address is given.
        if amper_debug::agent::may_connect(&second) {
            all.push(second);
            if fallback
                .first_until
                .is_some_and(|until| until > Instant::now())
            {
                all.swap(0, 1);
            }
        }
    }
    all
}

/// Records which of the [authorities] of `authority` answered.
pub(super) fn answered(authority: &str, by: &str) {
    let (host, _) = split(authority);
    if let Some(fallback) = HOSTS
        .lock()
        .expect("fallback hosts poisoned")
        .get_mut(&host.to_ascii_lowercase())
    {
        fallback.first_until = (by != authority).then(|| Instant::now() + CHOICE_TTL);
    }
}

/// The fallback of `host`, without brackets, as a certificate names it.
pub(super) fn certificate_name(host: &str) -> Option<String> {
    let hosts = HOSTS.lock().expect("fallback hosts poisoned");
    // An IPv6 literal is registered in brackets.
    hosts
        .get(&host.to_ascii_lowercase())
        .or_else(|| hosts.get(&format!("[{host}]")))
        .map(|fallback| fallback.host.trim_matches(['[', ']']).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fallback_keeps_the_port_and_leads_after_it_answered() {
        let name = "play.fallback-order.test:4433";
        assert_eq!(authorities(name), [name]);
        set_fallback_host("Play.fallback-order.test", "[::1]");
        assert_eq!(authorities(name), [name, "[::1]:4433"]);
        assert_eq!(
            authorities("other.test:4433"),
            ["other.test:4433"],
            "another host has no fallback"
        );

        answered(name, "[::1]:4433");
        assert_eq!(authorities(name), ["[::1]:4433", name]);
        answered(name, name);
        assert_eq!(authorities(name), [name, "[::1]:4433"]);
    }

    #[test]
    fn a_certificate_may_name_the_fallback_of_an_ipv6_host() {
        set_fallback_host("[2001:db8::7]", "play.fallback-ipv6.test");
        assert_eq!(
            certificate_name("2001:db8::7").as_deref(),
            Some("play.fallback-ipv6.test")
        );
    }

    #[test]
    fn an_ipv6_literal_splits_at_its_port_only() {
        assert_eq!(split("[::1]:4433"), ("[::1]", ":4433"));
        assert_eq!(split("[::1]"), ("[::1]", ""));
        assert_eq!(split("play.test"), ("play.test", ""));
    }
}
