use super::*;
use crate::{FileEntry, Manifest};
use ed25519_dalek::Signer as _;

const SEED: [u8; 32] = [7; 32];

fn keys() -> [[u8; 32]; 1] {
    [Manifest::public_key(&SEED)]
}

fn servers() -> SideFile {
    SideFile::new("game/linux/stable", "servers.json").unwrap()
}

#[track_caller]
fn refused(answer: SideAnswer) -> SideRefusal {
    match answer {
        SideAnswer::Refused(why) => why,
        other => panic!("not refused: {other:?}"),
    }
}

#[track_caller]
fn new(answer: SideAnswer) -> SideCopy {
    match answer {
        SideAnswer::New(copy) => copy,
        other => panic!("not new: {other:?}"),
    }
}

/// A side file with a signature made over `signed`.
fn grafted(counter: u64, signed: &[u8], content: &[u8]) -> Vec<u8> {
    let signature = ed25519_dalek::SigningKey::from_bytes(&SEED).sign(signed);
    let mut out = format!("{HEADER}{counter} {}\n", hex(&signature.to_bytes())).into_bytes();
    out.extend_from_slice(content);
    out
}

#[test]
fn a_file_is_good_for_any_listed_key_and_keeps_its_content() {
    for content in [&b""[..], b"\n\n", b"[1]\r\n", &[0, 255, 10, 13]] {
        let signed = servers().sign(5, content, &SEED).unwrap();
        let both = [Manifest::public_key(&[1; 32]), keys()[0]];
        let copy = new(servers().check(&signed, &both, None));
        assert_eq!(copy.content, content);
        assert_eq!(copy.counter, 5);
        for wrong in [&both[..1], &[]] {
            assert_eq!(
                refused(servers().check(&signed, wrong, None)),
                SideRefusal::BadSignature
            );
        }
    }
}

#[test]
fn a_file_passes_only_under_its_own_release_and_name() {
    let signed = servers().sign(5, b"[1]", &SEED).unwrap();
    for (release, name) in [
        ("game/linux/stable", "regions2.json"),
        ("game/linux/beta", "servers.json"),
        ("game/windows/stable", "servers.json"),
        ("other/linux/stable", "servers.json"),
    ] {
        let other = SideFile::new(release, name).unwrap();
        assert_eq!(
            refused(other.check(&signed, &keys(), None)),
            SideRefusal::BadSignature,
            "{release} {name}"
        );
    }
    // The border between the two names is signed as well.
    let a = SideFile::new("game", "ab").unwrap();
    let b = SideFile::new("gamea", "b").unwrap();
    let signed = a.sign(5, b"", &SEED).unwrap();
    assert_eq!(
        refused(b.check(&signed, &keys(), None)),
        SideRefusal::BadSignature
    );
}

#[test]
fn a_release_signature_and_a_side_file_signature_never_stand_in_for_each_other() {
    let mut manifest = Manifest {
        version: "v1".into(),
        pins: Vec::new(),
        regions: Vec::new(),
        files: vec![FileEntry {
            path: "game".into(),
            size: 1,
            sha256: "a".repeat(64),
        }],
        signature: None,
    };
    manifest.sign(&SEED);
    assert_eq!(
        refused(servers().check(&manifest.to_json(), &keys(), None)),
        SideRefusal::Malformed
    );
    let signature = manifest.signature.clone().unwrap();
    let mut posing = format!("{HEADER}1 {signature}\n").into_bytes();
    posing.extend_from_slice(&manifest.to_json());
    assert_eq!(
        refused(servers().check(&posing, &keys(), None)),
        SideRefusal::BadSignature
    );

    // Everything as expected except what the signature is for.
    let (hash, content) = (sha256(b"[1]"), b"[1]");
    let bytes = |purpose: &str| {
        serde_json::to_vec(&(purpose, "game/linux/stable", "servers.json", 1, &hash)).unwrap()
    };
    let good = grafted(1, &bytes("amper-update-side-file-v1"), content);
    new(servers().check(&good, &keys(), None));
    let bad = grafted(1, &bytes("amper-update-manifest-v1"), content);
    assert_eq!(
        refused(servers().check(&bad, &keys(), None)),
        SideRefusal::BadSignature
    );

    let signed = servers().sign(1, content, &SEED).unwrap();
    let (_, signature, _) = split(&signed).unwrap();
    manifest.signature = Some(hex(&signature));
    assert!(manifest.verify(&keys()).is_err());
}

#[test]
fn an_older_file_never_replaces_a_newer_one() {
    let sign = |counter, content: &[u8]| servers().sign(counter, content, &SEED).unwrap();
    let five = new(servers().check(&sign(5, b"five"), &keys(), None));
    let ask = |bytes: &[u8]| servers().check(bytes, &keys(), Some(&five));

    for counter in [0, 4] {
        for content in [&b"five"[..], b"four"] {
            assert_eq!(
                refused(ask(&sign(counter, content))),
                SideRefusal::Older {
                    offered: counter,
                    accepted: 5
                }
            );
        }
    }
    assert_eq!(
        refused(ask(&sign(5, b"other"))),
        SideRefusal::SameCounter { counter: 5 }
    );
    let SideAnswer::Unchanged(copy) = ask(&sign(5, b"five")) else {
        panic!("the same file is unchanged");
    };
    assert_eq!(copy, five);

    // The same content under a higher counter is a new file.
    assert_eq!(new(ask(&sign(6, b"five"))).counter, 6);
    assert_eq!(new(ask(&sign(u64::MAX, b"x"))).counter, u64::MAX);
}

#[test]
fn a_stored_copy_keeps_its_counter() {
    let sign = |counter, content: &[u8]| servers().sign(counter, content, &SEED).unwrap();
    let first = new(servers().check(&sign(5, b"five"), &keys(), None));
    let ten = new(servers().check(&sign(10, b"ten"), &keys(), Some(&first)));
    // Only the signed bytes are stored, so whatever is on the disk after a stop is one whole copy.
    let stored = new(servers().check(&ten.signed, &keys(), None));
    assert_eq!(stored, ten);
    assert_eq!(
        refused(servers().check(&sign(7, b"seven"), &keys(), Some(&stored))),
        SideRefusal::Older {
            offered: 7,
            accepted: 10
        }
    );
}

#[test]
fn any_change_to_a_published_file_is_refused() {
    let signed = servers().sign(12, b"[1,2]", &SEED).unwrap();
    for at in 0..signed.len() {
        for bit in 0..8 {
            let mut bad = signed.clone();
            bad[at] ^= 1 << bit;
            refused(servers().check(&bad, &keys(), None));
        }
        refused(servers().check(&signed[..at], &keys(), None));
    }
    let mut longer = signed.clone();
    longer.push(b'\n');
    refused(servers().check(&longer, &keys(), None));
}

#[test]
fn hostile_headers_are_malformed_and_never_panic() {
    let signature = "a".repeat(128);
    for header in [
        String::new(),
        "\n".into(),
        HEADER.into(),
        format!("{HEADER}\n"),
        format!("{HEADER}1 {signature}"),
        format!("{HEADER}1 \n"),
        format!("{HEADER}1  {signature}\n"),
        format!("{HEADER}+1 {signature}\n"),
        format!("{HEADER}01 {signature}\n"),
        format!("{HEADER}-1 {signature}\n"),
        format!("{HEADER}18446744073709551616 {signature}\n"),
        format!("{HEADER}1 {}\n", signature.to_uppercase()),
        format!("{HEADER}1 {}\n", "é".repeat(64)),
        format!("{HEADER}1 {signature} \n"),
        format!("{HEADER}1 {signature}\r\n"),
        format!("amper-side-file-v2 1 {signature}\n"),
        format!("{HEADER}1 {signature}{}\n", " ".repeat(500)),
    ] {
        assert_eq!(
            refused(servers().check(header.as_bytes(), &keys(), None)),
            SideRefusal::Malformed,
            "{header:?}"
        );
    }
    refused(servers().check(&[0xff; 300], &keys(), None));
    // The longest header still fits.
    let signed = servers().sign(u64::MAX, b"", &SEED).unwrap();
    new(servers().check(&signed, &keys(), None));
}

#[test]
fn a_file_over_the_bound_is_neither_signed_nor_read_on() {
    let header = servers().sign(1, b"", &SEED).unwrap().len();
    let most = vec![b'x'; MAX_SIDE_FILE as usize - header];
    let mut signed = servers().sign(1, &most, &SEED).unwrap();
    new(servers().check(&signed, &keys(), None));
    let answer = servers().fetch(&keys(), None, &mut |_, out| out.write_all(&signed));
    assert_eq!(new(answer).content, most);

    let over = vec![b'x'; most.len() + 1];
    assert!(servers().sign(1, &over, &SEED).is_err());
    signed.push(b'x');
    assert_eq!(
        refused(servers().check(&signed, &keys(), None)),
        SideRefusal::TooLarge
    );

    // Reading stops at the bound, whatever the transport makes of the failed write.
    let mut sent = 0;
    let answer = servers().fetch(&keys(), None, &mut |_, out| {
        for _ in 0..2 * MAX_SIDE_FILE / 1000 {
            if out.write_all(&[b'x'; 1000]).is_err() {
                break;
            }
            sent += 1000;
        }
        // A smaller write after the bound does not count as the file either.
        assert!(out.write_all(b"x").is_err());
        Err(io::ErrorKind::NotFound.into())
    });
    assert_eq!(refused(answer), SideRefusal::TooLarge);
    assert!(sent <= MAX_SIDE_FILE);
    let answer = servers().fetch(&keys(), None, &mut |_, out| {
        let _ = out.write_all(&signed);
        Ok(())
    });
    assert_eq!(refused(answer), SideRefusal::TooLarge);
}

#[test]
fn a_callers_transport_tells_missing_from_unreachable() {
    let signed = servers().sign(1, b"[1]", &SEED).unwrap();
    let answer = servers().fetch(&keys(), None, &mut |path, out| {
        assert_eq!(path, "side/servers.json");
        out.write_all(&signed)
    });
    assert_eq!(new(answer).content, b"[1]");
    // What came with an error is never used.
    let fail = |kind: io::ErrorKind| {
        servers().fetch(&keys(), None, &mut |_, out| {
            out.write_all(&signed)?;
            Err(kind.into())
        })
    };
    assert!(matches!(fail(io::ErrorKind::NotFound), SideAnswer::Missing));
    assert!(matches!(
        fail(io::ErrorKind::TimedOut),
        SideAnswer::Unreachable(error) if error.kind() == io::ErrorKind::TimedOut
    ));
}

#[test]
fn names_stay_in_the_side_folder_and_off_the_releases_own() {
    for good in ["servers.json", "a", "motd-2_en.txt", &"a".repeat(64 - 1)] {
        let file = SideFile::new("game", good).unwrap();
        assert_eq!(file.path(), format!("side/{good}"));
    }
    let (hash, long) = ("a".repeat(64), "b".repeat(65));
    for bad in [
        "",
        ".",
        "..",
        "../x",
        "a/b",
        "/a",
        "a\\b",
        "c:x",
        "a b",
        "a%2fb",
        "a?b",
        "a#b",
        "a\0",
        "A.json",
        "é",
        "x.",
        "con",
        "nul.json",
        "manifest.json",
        "regions.json",
        "files",
        "side",
        "update-manifest.json",
        "update-staging",
        "game.update-old",
        &hash,
        &long,
    ] {
        assert!(SideFile::new("game", bad).is_err(), "{bad:?}");
    }
    for bad in ["", "a b", "a\n", "é", &"r".repeat(129)] {
        assert!(SideFile::new(bad, "a").is_err(), "{bad:?}");
    }
}
