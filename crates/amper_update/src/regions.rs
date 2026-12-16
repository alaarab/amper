//! A game's servers, by region: what players see is the label ("US West") and its short tag
//! ("USW"), never an address or a certificate pin.
//!
//! The format is a JSON array of at most three entries:
//! `[{"label":"US West","tag":"USW","address":"host:4434","certHash":"<hex>"}]`, plus
//! `nextCertHash` for a certificate the server will switch to. A published install keeps it as
//! `regions.json` beside the executable, and the update manifest carries the current list, so
//! a renamed region or a renewed certificate reaches players with their next update check.
use crate::manifest::is_sha256;
use serde::{Deserialize, Serialize};

/// The most regions a list may name: the current format allows three.
pub const MAX_REGIONS: usize = 3;

/// One server a client may connect to: a player-facing label, an internal address and the
/// certificate pins that authenticate it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Region {
    /// What players see: at most 20 characters.
    pub label: String,
    /// A short form for tight spaces, at most 4 ASCII letters or digits. Empty: the label.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tag: String,
    /// `host:port`. Never shown to players.
    pub address: String,
    /// Hex SHA-256 of the server's self-signed certificate; absent for a CA certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_hash: Option<String>,
    /// The certificate the server switches to next, trusted alongside the current one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cert_hash: Option<String>,
    /// Whether this is the one region that keeps player profiles.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub profiles: bool,
}

impl Region {
    /// The tag, or the label when there is none.
    pub fn short(&self) -> &str {
        if self.tag.is_empty() {
            &self.label
        } else {
            &self.tag
        }
    }

    /// The pins to try, current first.
    pub fn pins(&self) -> Vec<String> {
        self.cert_hash
            .iter()
            .chain(&self.next_cert_hash)
            .cloned()
            .collect()
    }

    /// Takes the pins a server hands out (current first) when they continue this region's:
    /// the server's current pin is one this region already trusts. Returns whether it changed.
    pub fn renew(&mut self, pins: &[String]) -> bool {
        let Some(current) = pins.first() else {
            return false;
        };
        if !self.pins().contains(current) {
            return false;
        }
        let (cert, next) = (Some(current.clone()), pins.get(1).cloned());
        let changed = self.cert_hash != cert || self.next_cert_hash != next;
        (self.cert_hash, self.next_cert_hash) = (cert, next);
        changed
    }
}

/// Parses and checks a region list: at most three, labels and addresses distinct (ignoring
/// case), well-formed addresses and hashes, at most one region with profiles.
pub fn parse_regions(json: &str) -> Result<Vec<Region>, &'static str> {
    let regions: Vec<Region> =
        serde_json::from_str(json).map_err(|_| "expected a JSON array of regions")?;
    check_regions(&regions)?;
    Ok(regions)
}

pub fn check_regions(regions: &[Region]) -> Result<(), &'static str> {
    if regions.len() > MAX_REGIONS {
        return Err("at most three regions are supported");
    }
    for (i, region) in regions.iter().enumerate() {
        let label = region.label.trim();
        if label.is_empty()
            || label != region.label
            || label.chars().count() > 20
            || label.chars().any(char::is_control)
        {
            return Err("a region label must be 1 to 20 printable characters");
        }
        if region.tag.len() > 4 || !region.tag.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err("a region tag must be at most 4 letters or digits");
        }
        if !well_formed(&region.address) {
            return Err("a region address must be host:port");
        }
        if !region.pins().iter().all(|pin| is_sha256(pin)) {
            return Err("a region certificate hash must be 64 lowercase hex digits");
        }
        let earlier = &regions[..i];
        if earlier.iter().any(|r| {
            r.label.eq_ignore_ascii_case(label) || r.address.eq_ignore_ascii_case(&region.address)
        }) {
            return Err("repeated region label or address");
        }
        if region.profiles && earlier.iter().any(|r| r.profiles) {
            return Err("only one region can host profiles");
        }
    }
    Ok(())
}

pub fn regions_json(regions: &[Region]) -> String {
    serde_json::to_string_pretty(regions).expect("regions serialise")
}

/// `host:port` or `[v6]:port`, port 1 to 65535.
fn well_formed(address: &str) -> bool {
    let Some((host, port)) = address.rsplit_once(':') else {
        return false;
    };
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b':'))
        && port.parse::<u16>().is_ok_and(|p| p > 0)
}
