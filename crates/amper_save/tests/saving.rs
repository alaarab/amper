#![cfg(not(target_arch = "wasm32"))]
use amper_core::Rng;
use amper_save::*;
use serde::{Deserialize, Serialize};
use std::{fs, io};

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct World {
    rng: (u64, u64),
    pending: std::collections::VecDeque<u32>,
    positions: Vec<(u64, f64)>,
}
impl Saved for World {
    const NAME: &'static str = "world";
}
impl World {
    fn step(&mut self, input: u32) {
        let mut rng = Rng::from_checkpoint(self.rng);
        self.positions[0].1 += f64::from(input ^ rng.next_u32());
        self.rng = rng.checkpoint();
    }
}
fn snapshot(tick: u64) -> Snapshot {
    Snapshot::new(
        tick,
        Metadata {
            title: "雪".into(),
            thumbnail_png: vec![137, 80, 78, 71],
            ..Metadata::default()
        },
    )
}
#[test]
fn replay() -> io::Result<()> {
    for format in [Format::Json, Format::Binary] {
        let mut w = World {
            pending: (0..1000).map(|i| i * 31 % 113).collect(),
            rng: Rng::new(u64::MAX, 17).checkpoint(),
            positions: vec![(u64::MAX, -0.0), (7, 1.0000000000000002)],
        };
        for i in 0..25 {
            w.step(i)
        }
        let mut s = snapshot(25);
        s.capture(&w)?;
        let bytes = s.encode(format)?;
        let read = Snapshot::decode(&bytes)?;
        assert_eq!(read.tick, 25);
        assert_eq!(read.metadata, s.metadata);
        assert_eq!(read.encode(format)?, bytes);
        let mut loaded = read.restore::<World>()?;
        let mut again = snapshot(read.tick);
        again.capture(&loaded)?;
        assert_eq!(again.encode(format)?, bytes);
        let selected: Vec<_> = loaded
            .positions
            .iter()
            .copied()
            .filter(|(id, _)| *id == 7)
            .collect();
        let mut partial = snapshot(25);
        partial.capture(&Positions(selected))?;
        let subset = Snapshot::decode(&partial.encode(format)?)?.restore::<Positions>()?;
        assert_eq!(subset.0, vec![w.positions[1]]);
        for _ in 25..1025 {
            let a = w.pending.pop_front().unwrap();
            let b = loaded.pending.pop_front().unwrap();
            w.step(a);
            loaded.step(b);
            assert_eq!(w, loaded)
        }
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Old {
    hp: u32,
}
impl Saved for Old {
    const NAME: &'static str = "stats";
}
#[derive(Serialize, Deserialize)]
struct Stats {
    health: u32,
    armor: u32,
}
impl Saved for Stats {
    const NAME: &'static str = "stats";
    const VERSION: u32 = 3;
    fn migrate(from: u32, v: &mut serde_json::Value) -> io::Result<()> {
        match from {
            1 => v["health"] = v["hp"].take(),
            2 => v["armor"] = 10.into(),
            _ => return Err(io::Error::other("unknown schema")),
        }
        Ok(())
    }
}
#[test]
fn selected_component_and_migrations() -> io::Result<()> {
    let mut s = snapshot(5);
    s.capture(&Old { hp: 7 })?;
    assert!(s.capture(&Old { hp: 8 }).is_err());
    let read = Snapshot::decode(&s.encode(Format::Json)?)?;
    assert!(read.restore::<World>().is_err());
    let stats = read.restore::<Stats>()?;
    assert_eq!((stats.health, stats.armor), (7, 10));
    let mut new = snapshot(6);
    new.capture(&stats)?;
    assert_eq!(
        new.restore::<Old>().err().unwrap().kind(),
        io::ErrorKind::Unsupported
    );
    Ok(())
}

#[test]
fn recover_twice() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Slots::open(dir.path())?;
    assert!(store.load("../bad").is_err());
    store.save("a", &snapshot(1), Format::Binary)?;
    for tick in [2, 3] {
        store
            .save_async("a".into(), Format::Json, move || Ok(snapshot(tick)))?
            .join()
            .unwrap()?;
        assert_eq!(store.load("a")?.tick, tick);
        fs::write(dir.path().join("slot-a.sav"), b"AMP1")?;
        assert_eq!(store.load("a")?.tick, 1);
    }
    assert_eq!(store.list()?["a"].as_ref().unwrap().title, "雪");
    Ok(())
}
#[test]
fn cadence_and_corruption() -> io::Result<()> {
    let mut timer = Autosave::default();
    timer.saved(10);
    let interval = 5.try_into().unwrap();
    assert!(!timer.due(14, interval));
    assert!(timer.due(15, interval));
    assert!(timer.due(1, interval));
    for format in [Format::Binary, Format::Json] {
        let mut b = snapshot(0).encode(format)?;
        let index = b.len() / 2;
        b[index] ^= 1;
        assert!(Snapshot::decode(&b).is_err());
    }
    Ok(())
}

#[test]
fn large_world() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Slots::open(dir.path())?;
    let world = World {
        pending: Default::default(),
        rng: (1, 2),
        positions: (0..100_000).map(|i| (i, i as f64 / 3.)).collect(),
    };
    let mut s = snapshot(1);
    s.capture(&world)?;
    store.save("large", &s, Format::Binary)?;
    assert_eq!(store.load("large")?.restore::<World>()?, world);
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Positions(Vec<(u64, f64)>);
impl Saved for Positions {
    const NAME: &'static str = "positions";
}
#[test]
fn reject_unreadable_and_trailing_data() -> io::Result<()> {
    #[derive(Serialize, Deserialize)]
    struct Optional(Option<f64>);
    impl Saved for Optional {
        const NAME: &'static str = "optional";
    }
    #[derive(Serialize, Deserialize)]
    struct Deep(serde_json::Value);
    impl Saved for Deep {
        const NAME: &'static str = "deep";
    }
    let mut s = snapshot(9);
    assert!(s.capture(&Optional(Some(f64::NAN))).is_err());
    let deep = (0..140).fold(serde_json::Value::Null, |v, _| {
        serde_json::Value::Array(vec![v])
    });
    assert!(s.capture(&Deep(deep)).is_err());
    let bytes = s.encode(Format::Binary)?;
    let mut twice = bytes.clone();
    twice.extend_from_slice(&bytes[36..]);
    assert!(Snapshot::decode(&twice).is_err());
    let mut junk = bytes;
    junk.push(0);
    assert!(Snapshot::decode(&junk).is_err());
    Ok(())
}

#[test]
fn preserve_future_slots_and_report_recovery() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let slots = Slots::open(dir.path())?;
    let primary = dir.path().join("slot-a.sav");
    slots.save("a", &snapshot(1), Format::Binary)?;
    slots.save("a", &snapshot(2), Format::Binary)?;
    let mut future = fs::read(&primary)?;
    future[3] = b'2';
    let mut json: serde_json::Value = serde_json::from_slice(&snapshot(3).encode(Format::Json)?)?;
    json[1]["format"] = 2.into();
    for bytes in [
        future,
        serde_json::to_vec(&json)?,
        br#"[null,{"format":2,"renamed":true}]"#.to_vec(),
    ] {
        fs::write(&primary, &bytes)?;
        assert_eq!(
            slots.load("a").err().unwrap().kind(),
            io::ErrorKind::Unsupported
        );
        assert_eq!(
            slots
                .save("a", &snapshot(4), Format::Json)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Unsupported
        );
        assert_eq!(fs::read(&primary)?, bytes);
    }
    fs::remove_file(primary)?;
    assert_eq!(
        slots.load("a")?.recovered_from,
        Some(io::ErrorKind::NotFound)
    );
    fs::write(dir.path().join("slot-a.bak"), b"bad")?;
    slots.save("b", &snapshot(8), Format::Binary)?;
    let list = slots.list()?;
    assert!(list["a"].is_err() && list["b"].is_ok());
    Ok(())
}

#[test]
fn refuse_lossy_options() -> io::Result<()> {
    #[derive(Serialize, Deserialize)]
    struct Nested(Option<Option<u32>>);
    impl Saved for Nested {
        const NAME: &'static str = "nested";
    }
    let mut state = snapshot(1);
    assert!(state.capture(&Nested(Some(None))).is_err());
    state.capture(&Nested(Some(Some(7))))?;
    assert_eq!(state.restore::<Nested>()?.0, Some(Some(7)));
    Ok(())
}

#[test]
fn prevent_autosave_downgrades() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let slots = Slots::open(dir.path())?;
    let mut new = snapshot(9);
    new.capture(&Stats {
        health: 8,
        armor: 1,
    })?;
    let mut old = snapshot(1);
    old.capture(&Old { hp: 1 })?;
    slots.save("auto", &old, Format::Binary)?;
    slots.save("auto", &new, Format::Json)?;
    for state in [&old, &snapshot(0)] {
        assert_eq!(
            slots
                .save("auto", state, Format::Binary)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Unsupported
        );
        assert_eq!(slots.load("auto")?.tick, 9);
    }
    let primary = dir.path().join("slot-auto.sav");
    fs::write(&primary, b"AMP0")?;
    assert_eq!(slots.load("auto")?.tick, 1);
    slots.save("auto", &new, Format::Binary)?;
    slots.save("auto", &new, Format::Binary)?;
    fs::write(&primary, b"AMP1")?;
    assert_eq!(
        slots.save("auto", &old, Format::Json).unwrap_err().kind(),
        io::ErrorKind::Unsupported
    );
    assert_eq!(slots.load("auto")?.tick, 9);
    Ok(())
}

#[test]
fn regression_damaged_json_format_recovers_backup() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let slots = Slots::open(dir.path())?;
    slots.save("a", &snapshot(1), Format::Json)?;
    slots.save("a", &snapshot(2), Format::Json)?;
    let path = dir.path().join("slot-a.sav");
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    json[1]["format"] = 0.into();
    fs::write(path, serde_json::to_vec(&json)?)?;
    let recovered = slots.load("a")?;
    assert_eq!(recovered.tick, 1);
    assert_eq!(recovered.recovered_from, Some(io::ErrorKind::InvalidData));
    slots.save("a", &snapshot(3), Format::Json)?;
    assert_eq!(slots.load("a")?.tick, 3);
    Ok(())
}

#[test]
fn menu_reads_the_small_copy_and_never_a_stale_one() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let file = |name: &str| dir.path().join(name);
    let store = Slots::open(dir.path())?;
    let titled = |title: &str| {
        let mut state = snapshot(1);
        state.metadata.title = title.into();
        state
    };
    for format in [Format::Json, Format::Binary] {
        store.save("a", &titled("new"), format)?;
        let title = || -> io::Result<String> {
            let mut menu = store.menu()?;
            assert_eq!(menu.len(), 1);
            menu.remove("a").unwrap().map(|metadata| metadata.title)
        };
        // Damage far into the save shows that the menu did not read that far.
        let saved = fs::read(file("slot-a.sav"))?;
        let mut long = titled("long");
        long.metadata.thumbnail_png = (0..4096).map(|i| (i * 37 % 251) as u8).collect();
        store.save("a", &long, format)?;
        let mut damaged = fs::read(file("slot-a.sav"))?;
        *damaged.last_mut().unwrap() ^= 1;
        fs::write(file("slot-a.sav"), &damaged)?;
        assert_eq!(title()?, "long");
        assert_eq!(store.load("a")?.metadata.title, "new");
        // An older version replaces the save and leaves the copy.
        fs::write(file("slot-a.sav"), &saved)?;
        assert_eq!(title()?, "new");
        for card in [None, Some(&b"{"[..])] {
            match card {
                Some(text) => fs::write(file("slot-a.card"), text)?,
                None => fs::remove_file(file("slot-a.card"))?,
            }
            assert_eq!(title()?, "new");
        }
        // Without the save the previous generation counts, not the copy.
        store.save("a", &titled("last"), format)?;
        fs::remove_file(file("slot-a.sav"))?;
        assert_eq!(title()?, "new");
        for name in ["slot-a.bak", "slot-a.card"] {
            fs::remove_file(file(name))?;
        }
        assert!(store.menu()?.is_empty());
    }
    Ok(())
}

#[test]
fn a_damaged_menu_copy_gives_way_to_the_save_and_an_old_one_still_counts() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let card = dir.path().join("slot-a.card");
    let slots = Slots::open(dir.path())?;
    let mut state = snapshot(1);
    state.metadata.title = "Level 1".into();
    slots.save("a", &state, Format::Binary)?;
    let title = || -> io::Result<String> {
        let entry = slots.menu()?.remove("a").unwrap();
        entry.map(|metadata| metadata.title)
    };
    let saved = fs::read_to_string(&card)?;
    let changed = saved.replace("Level 1", "Level 9");
    assert_ne!(saved, changed);
    fs::write(&card, &changed)?;
    assert_eq!(title()?, "Level 1");

    // Versions up to 0.3.29 wrote only the first line. The menu takes the title from it.
    let old = changed.lines().next().unwrap();
    fs::write(&card, old)?;
    assert_eq!(title()?, "Level 9");
    Ok(())
}
