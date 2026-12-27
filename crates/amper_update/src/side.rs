//! A small signed file beside a release, such as a list of servers, that changes more often than
//! the build. A program without one never asks for it.
//!
//! The published file is one header line and then the content as it was given:
//! `amper-side-file-v1 <counter> <signature>`. The signature covers a purpose of its own, the
//! release, the name, the counter and the content's SHA-256. The release and the name are not
//! in the file: the program that asks says what it expects.

use crate::manifest::{hex, invalid, is_sha256, reserved, safe_path, signed_by, unhex};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fmt,
    io::{self, Write},
};

/// The largest side file, with its header line.
pub const MAX_SIDE_FILE: u64 = 1 << 20;

/// Start of the header line. The number is the format's version.
const HEADER: &str = "amper-side-file-v1 ";
/// Longer than any header line: the start, 20 digits, a space and 128 hex digits.
const MAX_HEADER: usize = 192;
/// What the signature is for, so that no other signature by a release key passes as one.
const PURPOSE: &str = "amper-update-side-file-v1";

/// Which side file a program expects, or a publish makes. Both sides name it the same way.
///
/// ```
/// use amper_update::{Manifest, SideAnswer, SideFile};
///
/// // The publish. The seed is the release key's, read as for Manifest::sign.
/// # let seed = [7; 32];
/// let servers = SideFile::new("my-game/windows/stable", "servers.json")?;
/// let published = servers.sign(12, br#"["eu.example.com:4434"]"#, &seed)?;
/// assert_eq!(servers.path(), "side/servers.json"); // in the release directory
///
/// // The program, with the key it has built in and the mark it stored last time.
/// # let keys = [Manifest::public_key(&seed)];
/// let answer = servers.check(&published, &keys, None);
/// let SideAnswer::New(copy) = answer else { panic!("{answer:?}") };
/// assert_eq!(copy.content, br#"["eu.example.com:4434"]"#);
/// assert_eq!(copy.mark.counter, 12);
///
/// // An older copy is refused from now on.
/// let older = servers.sign(11, b"[]", &seed)?;
/// let answer = servers.check(&older, &keys, Some(&copy.mark));
/// assert!(matches!(answer, SideAnswer::Refused(_)));
/// # Ok::<(), std::io::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SideFile {
    release: String,
    name: String,
}

/// The newest side file a program accepted. The program stores it, one for each [SideFile], and
/// passes it to the next check.
///
/// Store the content first and the mark after it: a stop between the two then only means that the
/// same file counts as new once more. Without a stored mark any file signed for this name is
/// accepted, also an old one. To avoid that on the first start, ship a signed copy with the build
/// and take the mark from [SideFile::check] on it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideMark {
    /// The counter the file was signed with.
    pub counter: u64,
    /// Lowercase hex SHA-256 of the content.
    pub sha256: String,
}

/// A side file whose signature and counter are good.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SideCopy {
    /// The content as it was signed.
    pub content: Vec<u8>,
    /// What to store and pass to the next check.
    pub mark: SideMark,
}

/// What came of asking for a side file. Only the first two carry content; after any other answer
/// the program goes on with the copy it has.
#[derive(Debug)]
pub enum SideAnswer {
    /// Newer than the mark, or the first one: store the content, then its mark.
    New(
        /// The checked file.
        SideCopy,
    ),
    /// The file the mark names. It is here for a program that lost its copy.
    Unchanged(
        /// The checked file.
        SideCopy,
    ),
    /// The host answered that it has no such file.
    Missing,
    /// No answer, a broken one, or one that says nothing about the file, such as HTTP 503.
    Unreachable(
        /// What the transport reported.
        io::Error,
    ),
    /// Something arrived that must not be used.
    Refused(
        /// Why not.
        SideRefusal,
    ),
}

/// Why a side file was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideRefusal {
    /// Larger than [MAX_SIDE_FILE].
    TooLarge,
    /// Not a side file.
    Malformed,
    /// Not signed by one of the keys for this release and name, or changed afterwards.
    BadSignature,
    /// Signed, but older than the newest one accepted.
    Older {
        /// The counter of the file that arrived.
        offered: u64,
        /// The counter of the mark.
        accepted: u64,
    },
    /// Signed with the counter of the mark, but with other content: a publish forgot to raise it.
    SameCounter {
        /// The counter of both files.
        counter: u64,
    },
}

impl fmt::Display for SideRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "side file is too large"),
            Self::Malformed => write!(f, "not a side file"),
            Self::BadSignature => write!(f, "side file has no good signature for this name"),
            Self::Older { offered, accepted } => {
                write!(f, "side file {offered} is older than {accepted}")
            }
            Self::SameCounter { counter } => {
                write!(f, "another side file was signed with counter {counter}")
            }
        }
    }
}

impl std::error::Error for SideRefusal {}

impl SideFile {
    /// The file `name` of `release`.
    ///
    /// `release` says which game, platform and channel the file is for, such as
    /// `my-game/windows/stable`: 1 to 128 printable ASCII characters without spaces. It is signed
    /// and never used as a path, so releases that share a key cannot take each other's files.
    ///
    /// `name` is 1 to 64 lowercase letters, digits, `.`, `-` and `_`. Names that a release or the
    /// updater uses itself, such as `manifest.json`, are refused, and so are device names of
    /// Windows.
    pub fn new(release: &str, name: &str) -> io::Result<Self> {
        let release_ok =
            (1..=128).contains(&release.len()) && release.bytes().all(|b| b.is_ascii_graphic());
        if !release_ok {
            return Err(invalid(format!("bad release for a side file: {release:?}")));
        }
        let name_ok = name.len() <= 64
            && name
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_'))
            && safe_path(name).is_some()
            && !reserved(name)
            && !is_sha256(name)
            && !["manifest.json", "regions.json", "files", "side"].contains(&name);
        if !name_ok {
            return Err(invalid(format!("bad name for a side file: {name:?}")));
        }
        Ok(Self {
            release: release.to_owned(),
            name: name.to_owned(),
        })
    }

    /// Where the file lies in the release directory: `side/<name>`, away from the manifest and
    /// the files of the build.
    pub fn path(&self) -> String {
        format!("side/{}", self.name)
    }

    /// The bytes to publish at [path](Self::path), signed with the release key's 32-byte Ed25519
    /// seed ([crate::Manifest::sign]). Keep the seed off the update server.
    ///
    /// Raise `counter` with every change; a program refuses a lower one, and the same one with
    /// other content. It can never go back, so do not start near the largest number.
    pub fn sign(&self, counter: u64, content: &[u8], seed: &[u8; 32]) -> io::Result<Vec<u8>> {
        use ed25519_dalek::Signer as _;
        let key = ed25519_dalek::SigningKey::from_bytes(seed);
        let signature = key.sign(&self.signed_bytes(counter, &sha256(content)));
        let mut out = format!("{HEADER}{counter} {}\n", hex(&signature.to_bytes())).into_bytes();
        if (out.len() + content.len()) as u64 > MAX_SIDE_FILE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                SideRefusal::TooLarge,
            ));
        }
        out.extend_from_slice(content);
        Ok(out)
    }

    /// Checks bytes the program already has, such as a copy shipped with the build. `keys` are
    /// the game's release keys, current first, and `accepted` is the mark of the newest file
    /// accepted so far ([SideMark]). The answer is never [SideAnswer::Missing] or
    /// [SideAnswer::Unreachable].
    ///
    /// A program with its own transport should prefer [fetch](Self::fetch), which stops reading
    /// at [MAX_SIDE_FILE].
    pub fn check(
        &self,
        bytes: &[u8],
        keys: &[[u8; 32]],
        accepted: Option<&SideMark>,
    ) -> SideAnswer {
        if bytes.len() as u64 > MAX_SIDE_FILE {
            return SideAnswer::Refused(SideRefusal::TooLarge);
        }
        let Some((counter, signature, content)) = split(bytes) else {
            return SideAnswer::Refused(SideRefusal::Malformed);
        };
        let sha256 = sha256(content);
        if !signed_by(keys, &self.signed_bytes(counter, &sha256), &signature) {
            return SideAnswer::Refused(SideRefusal::BadSignature);
        }
        let mut new = true;
        if let Some(accepted) = accepted {
            if counter < accepted.counter {
                return SideAnswer::Refused(SideRefusal::Older {
                    offered: counter,
                    accepted: accepted.counter,
                });
            }
            new = counter > accepted.counter;
            if !new && sha256 != accepted.sha256 {
                return SideAnswer::Refused(SideRefusal::SameCounter { counter });
            }
        }
        let copy = SideCopy {
            content: content.to_vec(),
            mark: SideMark { counter, sha256 },
        };
        if new {
            SideAnswer::New(copy)
        } else {
            SideAnswer::Unchanged(copy)
        }
    }

    /// Gets the file with the caller's transport and checks it ([check](Self::check)). `get`
    /// receives [path](Self::path) and writes the body. When the host has no such file it returns
    /// [io::ErrorKind::NotFound], and for any other failure another kind. Writing more than
    /// [MAX_SIDE_FILE] bytes fails, so `get` should stop at a failed write.
    ///
    /// With the feature `http`, `HttpSource::side_file` does this for an HTTPS host.
    pub fn fetch(
        &self,
        keys: &[[u8; 32]],
        accepted: Option<&SideMark>,
        get: &mut dyn FnMut(&str, &mut dyn Write) -> io::Result<()>,
    ) -> SideAnswer {
        let mut body = Bounded::default();
        let result = get(&self.path(), &mut body);
        match result {
            // First, since a transport may report the failed write in its own way or not at all.
            _ if body.overrun => SideAnswer::Refused(SideRefusal::TooLarge),
            Ok(()) => self.check(&body.bytes, keys, accepted),
            Err(error) if error.kind() == io::ErrorKind::NotFound => SideAnswer::Missing,
            Err(error) => SideAnswer::Unreachable(error),
        }
    }

    fn signed_bytes(&self, counter: u64, sha256: &str) -> Vec<u8> {
        serde_json::to_vec(&(PURPOSE, &self.release, &self.name, counter, sha256))
            .expect("strings and a number serialise")
    }
}

/// The counter, signature and content of a published file, or `None` when it is not one.
fn split(bytes: &[u8]) -> Option<(u64, [u8; 64], &[u8])> {
    let end = bytes.iter().take(MAX_HEADER).position(|b| *b == b'\n')?;
    let line = std::str::from_utf8(&bytes[..end]).ok()?;
    let (digits, signature) = line.strip_prefix(HEADER)?.split_once(' ')?;
    let counter: u64 = digits.parse().ok()?;
    // One spelling only: no sign, no leading zeros.
    (counter.to_string() == digits).then_some(())?;
    Some((counter, unhex(signature)?, &bytes[end + 1..]))
}

fn sha256(content: &[u8]) -> String {
    hex(&Sha256::digest(content))
}

/// Keeps at most [MAX_SIDE_FILE] bytes and fails once there are more.
#[derive(Default)]
struct Bounded {
    bytes: Vec<u8>,
    overrun: bool,
}

impl Write for Bounded {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.overrun || (self.bytes.len() + data.len()) as u64 > MAX_SIDE_FILE {
            self.overrun = true;
            return Err(invalid("side file is too large"));
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
