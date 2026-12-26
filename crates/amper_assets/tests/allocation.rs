//! A corrupt pack must fail with a specific error and without reserving what its headers claim, and a plain-file
//! load must hold its file once. A counting allocator measures the most heap each load held beyond what was
//! live when it began. A dedicated
//! integration binary, so the instrumentation applies only here.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[cfg(not(target_arch = "wasm32"))]
mod support;

#[cfg(not(target_arch = "wasm32"))]
use amper_assets::{Assets, FileState, TextureSupport};
use amper_assets::{
    Mip, Model, PackStep, RustBlockEncoder, Texture, TextureFormat, TextureUsage, ZpakStream,
    read_zpak, write_zpak,
};
#[cfg(not(target_arch = "wasm32"))]
use amper_client_core::DataPath;

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: Every call forwards the original pointer and layout to System.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(live, Relaxed);
        // SAFETY: The caller supplies a valid layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Relaxed);
        // SAFETY: The pointer and layout refer to the allocation being freed.
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(live, Relaxed);
        // SAFETY: The caller supplies a valid layout.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // A growing reallocation may hold the old and the new block at once.
        let live = LIVE.fetch_add(size, Relaxed) + size;
        PEAK.fetch_max(live, Relaxed);
        LIVE.fetch_sub(layout.size(), Relaxed);
        // SAFETY: The pointer, old layout, and new size satisfy the caller's contract.
        unsafe { System.realloc(pointer, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The decoder's fixed working memory (zstd tables, scratch, error strings), measured at up to 270 KiB.
const FIXED: usize = 512 * 1024;
/// What a failed load may hold per input byte: the 16x a frame may claim unproven, with room for the input copy.
const PER_INPUT_BYTE: usize = 24;

/// Held for a whole test: the counters are process-wide, so tests that allocate must not overlap.
fn alone() -> std::sync::MutexGuard<'static, ()> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

/// Runs `load` and returns its result with the peak heap it added.
fn measured<T>(load: impl FnOnce() -> T) -> (T, usize) {
    let before = LIVE.load(Relaxed);
    PEAK.store(before, Relaxed);
    let result = load();
    (result, PEAK.load(Relaxed).saturating_sub(before))
}

/// Feeds the stream decoder the way a download does: no known length, a few bytes at a time.
fn stream(bytes: &[u8]) -> Result<Model, String> {
    let mut pack = ZpakStream::default();
    let mut rest = bytes;
    loop {
        match pack.advance().map_err(|error| error.to_string())? {
            PackStep::NeedBytes if rest.is_empty() => {
                return pack.finish().map_err(|error| error.to_string());
            }
            PackStep::NeedBytes => {
                let (chunk, tail) = rest.split_at(rest.len().min(7));
                pack.push(chunk).map_err(|error| error.to_string())?;
                rest = tail;
            }
            PackStep::Complete => return pack.finish().map_err(|error| error.to_string()),
            _ => {}
        }
    }
}

/// Asserts that both readers reject `bytes` with `expected` in the error, within the allocation bound.
fn rejects(name: &str, bytes: &[u8], expected: &str) {
    rejects_as(name, bytes, expected, expected);
}

/// `rejects`, where the reader that knows the pack's length reports the lie itself and the stream reader, which
/// cannot, reports the bytes running out.
fn rejects_as(name: &str, bytes: &[u8], whole_error: &str, stream_error: &str) {
    let bound = FIXED + PER_INPUT_BYTE * bytes.len();
    let (whole, whole_peak) = measured(|| read_zpak(bytes).map_err(|error| error.to_string()));
    let (streamed, stream_peak) = measured(|| stream(bytes));
    println!(
        "{name}: {} input bytes, peak {whole_peak} whole / {stream_peak} streamed, bound {bound}",
        bytes.len()
    );
    for (reader, result, peak, expected) in [
        ("whole", whole, whole_peak, whole_error),
        ("stream", streamed, stream_peak, stream_error),
    ] {
        let error = result.expect_err(name);
        assert!(error.contains(expected), "{name} ({reader}): {error}");
        assert!(
            peak <= bound,
            "{name} ({reader}) held {peak} bytes, bound {bound}"
        );
    }
}

fn header(packed: u32, unpacked: u32) -> Vec<u8> {
    let mut bytes = b"ZPAK\x01\0\0\0".to_vec();
    bytes.extend(packed.to_le_bytes());
    bytes.extend(unpacked.to_le_bytes());
    bytes
}

fn textured() -> Vec<u8> {
    let model = Model {
        textures: vec![Texture {
            name: "paint".into(),
            usage: TextureUsage::Color,
            format: TextureFormat::Rgba8Srgb,
            mips: vec![Mip {
                width: 4,
                height: 4,
                bytes: (0..64).collect(),
            }],
        }],
        ..Model::default()
    };
    write_zpak(&model, 4, &RustBlockEncoder).unwrap()
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

#[test]
fn truncated_headers_fail_without_reserving_anything() {
    let _alone = alone();
    rejects("empty", &[], "truncated APAK data");
    rejects("half a header", &header(64, 64)[..8], "truncated APAK data");
    rejects(
        "header missing a byte",
        &header(64, 64)[..15],
        "truncated APAK data",
    );
}

#[test]
fn a_model_section_larger_than_the_pack_reserves_only_what_arrived() {
    let _alone = alone();
    // The largest section a header may declare: 512 MiB packed, 256 MiB decoded, with nothing behind it.
    let largest = header((512 << 20) - 16, 256 << 20);
    let (result, peak) = measured(|| read_zpak(&largest).map_err(|error| error.to_string()));
    let error = result.unwrap_err();
    assert!(
        error.contains("claims to end at byte 536870912 but the pack has 16 bytes"),
        "{error}"
    );
    assert!(peak <= FIXED, "{peak}");
    // A download has no length to compare with, so it fails when the bytes run out, having grown only with them.
    let mut with_some = largest.clone();
    with_some.extend([0x5a; 4096]);
    let (result, peak) = measured(|| stream(&with_some));
    assert_eq!(result.unwrap_err(), "truncated APAK data");
    println!(
        "lying model section: {} input bytes, peak {peak} streamed",
        with_some.len()
    );
    assert!(peak <= FIXED + PER_INPUT_BYTE * with_some.len(), "{peak}");

    rejects(
        "packed size overflows the limit",
        &header(u32::MAX, 16),
        "exceeds the size limit",
    );
    rejects(
        "decoded size overflows the limit",
        &header(16, u32::MAX),
        "exceeds the size limit",
    );
    rejects("zero-length model section", &header(0, 0), "");
}

#[test]
fn a_frame_that_decodes_to_less_than_it_claims_never_gets_its_claim() {
    let _alone = alone();
    // A real, tiny zstd frame whose header claims the 256 MiB maximum.
    let pack = write_zpak(&Model::default(), 4, &RustBlockEncoder).unwrap();
    let packed = u32_at(&pack, 8);
    let mut lying = header(packed, 256 << 20);
    lying.extend(&pack[16..]);
    rejects(
        "model frame claims 256 MiB",
        &lying,
        "invalid zstd frame length",
    );
    // The honest pack still loads.
    assert_eq!(read_zpak(&pack).unwrap(), Model::default());
    assert_eq!(stream(&pack).unwrap(), Model::default());
}

#[test]
fn vertex_color_sets_are_bounded_and_checked_before_the_next_set() {
    use ruzstd::encoding::{CompressionLevel, compress_to_vec};
    use serde_json::json;

    fn blob(payload: &mut Vec<u8>, bytes: &[u8]) {
        payload.extend((bytes.len() as u32).to_le_bytes());
        payload.extend_from_slice(bytes);
    }

    let _alone = alone();
    let pack = |sets: u32, lengths: &[usize]| {
        let mut payload = Vec::new();
        for info in [
            json!({"skin":null,"sidecar":amper_assets::AnimSidecar::default(),
                   "materials":[],"textures":[],"warnings":[]}),
            json!({"lod":0,"transform":amper_client_core::glam::Mat4::IDENTITY,"skinned":false}),
        ] {
            blob(&mut payload, &serde_json::to_vec(&info).unwrap());
            payload.extend(1_u32.to_le_bytes());
        }
        blob(&mut payload, br#"{"material":null,"bounds":{"min":[0,0,0],"max":[0,0,0]},"uv_scale":[1,1],"uv_offset":[0,0]}"#);
        blob(&mut payload, &[0; 3 * size_of::<amper_assets::Vertex>()]);
        payload.push(0);
        blob(&mut payload, &[0, 0, 1, 0, 2, 0]);
        payload.push(0);
        payload.extend(sets.to_le_bytes());
        for &len in lengths {
            blob(&mut payload, &vec![0; 4 * len]);
        }
        payload.extend(0_u32.to_le_bytes());
        let frame = compress_to_vec(payload.as_slice(), CompressionLevel::Fastest);
        let mut pack = header(frame.len() as u32, payload.len() as u32);
        pack.extend(frame);
        pack
    };

    assert!(read_zpak(&pack(8, &[3; 8])).is_ok());
    for sets in [9, 60_000_000] {
        rejects(
            "too many colors",
            &pack(sets, &[]),
            "too many APAK vertex color sets",
        );
    }
    // The missing later sets must never be read after the first wrong length.
    rejects(
        "empty colors",
        &pack(8, &[3, 0]),
        "invalid APAK vertex color count",
    );
}

#[test]
fn texture_sizes_are_checked_against_the_pack() {
    let _alone = alone();
    let pack = textured();
    let texture = 16 + u32_at(&pack, 8) as usize;
    assert!(read_zpak(&pack).is_ok());

    let mut long = pack.clone();
    long[texture..texture + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    rejects(
        "texture length overflows the limit",
        &long,
        "exceeds the size limit",
    );

    let mut past_end = pack.clone();
    let claimed = (pack.len() - texture - 4) as u32 + (64 << 20);
    past_end[texture..texture + 4].copy_from_slice(&claimed.to_le_bytes());
    let (result, peak) = measured(|| read_zpak(&past_end).map_err(|error| error.to_string()));
    let error = result.unwrap_err();
    assert!(
        error.contains("APAK texture claims to end at byte"),
        "{error}"
    );
    assert!(
        error.contains(&format!("the pack has {} bytes", pack.len())),
        "{error}"
    );
    assert!(peak <= FIXED + PER_INPUT_BYTE * pack.len(), "{peak}");
    let (result, peak) = measured(|| stream(&past_end));
    assert!(result.is_err());
    assert!(peak <= FIXED + PER_INPUT_BYTE * pack.len(), "{peak}");

    rejects_as(
        "texture cut short",
        &pack[..pack.len() - 1],
        "APAK texture claims to end at byte",
        "truncated APAK data",
    );
    rejects(
        "texture header cut short",
        &pack[..texture + 40],
        "truncated APAK data",
    );
}

#[test]
fn a_mip_that_claims_megabytes_from_a_few_bytes_is_not_allocated() {
    let _alone = alone();
    let mut pack = textured();
    let ktx = 16 + u32_at(&pack, 8) as usize + 4;
    let levels = u32_at(&pack, ktx + 40) as usize;
    assert!(levels >= 2, "{levels}");
    // Same blocks, declared as a 4096 px texture: the level index is rewritten to match, so only decoding the
    // frames can show that they hold a few bytes each.
    let block = u32_at(&pack, ktx + 80 + 16) as usize;
    for at in [20, 24] {
        pack[ktx + at..ktx + at + 4].copy_from_slice(&4096_u32.to_le_bytes());
    }
    for level in 0..levels {
        let side = (4096_usize >> level) / 4;
        let entry = ktx + 80 + level * 24 + 16;
        pack[entry..entry + 8].copy_from_slice(&((side * side * block) as u64).to_le_bytes());
    }
    rejects(
        "mips claim a 4096 px texture",
        &pack,
        "invalid zstd frame length",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_plain_file_is_held_once_while_it_loads() {
    let _alone = alone();
    const SIZE: usize = 8 << 20;
    let path = std::env::temp_dir().join(format!("amper-single-copy-{}", std::process::id()));
    std::fs::write(&path, vec![0xa5; SIZE]).unwrap();
    let mut assets = Assets::default();
    let (id, peak) = measured(|| {
        let id = assets.request_file(DataPath::new(&path));
        support::until("the plain file", || {
            assets.poll(|_| {});
            !matches!(assets.file(id), FileState::Loading)
        });
        id
    });
    let _ = std::fs::remove_file(&path);
    let FileState::Ready(bytes) = assets.file(id) else {
        panic!("file did not load");
    };
    assert_eq!(bytes.len(), SIZE);
    assert!(bytes.iter().all(|&byte| byte == 0xa5));
    println!("plain file: {SIZE} bytes, peak {peak}");
    // One copy of the file and the reader thread's bookkeeping; it was two copies of the file.
    assert!(
        peak < SIZE + FIXED,
        "an {SIZE} byte file held {peak} bytes while loading"
    );
}

/// Levels a device never uses must not be unpacked beside those it does, and a conversion must not
/// find the whole model in memory twice.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_model_loads_without_the_levels_the_device_never_uses() {
    let _alone = alone();
    const EDGE: u32 = 2048;
    let mips: Vec<_> = (0..=EDGE.ilog2())
        .map(|level| {
            let edge = EDGE >> level;
            Mip {
                width: edge,
                height: edge,
                bytes: vec![0; TextureFormat::Bc7Srgb.byte_len(edge, edge).unwrap()],
            }
        })
        .collect();
    let packed: Vec<usize> = mips.iter().map(|mip| mip.bytes.len()).collect();
    let model = Model {
        textures: vec![Texture {
            name: "paint".into(),
            usage: TextureUsage::Color,
            format: TextureFormat::Bc7Srgb,
            mips,
        }],
        ..Model::default()
    };
    let pack = write_zpak(&model, EDGE, &RustBlockEncoder).unwrap();
    drop(model);
    let below: usize = packed[1..].iter().sum();
    for (bc, max_edge) in [(true, 8192), (true, EDGE / 2), (false, 8192)] {
        let mut assets = Assets::default();
        assets.set_texture_support(TextureSupport {
            bc,
            astc: false,
            max_edge,
        });
        let source = DataPath::from_bytes("paint.zpak", pack.clone(), 0);
        let (id, peak) = measured(|| {
            let id = assets.request_path(source, None, false).unwrap();
            support::until("the model", || {
                assets.poll(|_| {});
                assets.model_complete(id)
            });
            id
        });
        let texture = &assets.model(id).unwrap().textures[0];
        let held = assets.cpu_texture_bytes();
        let (first, expected, extra) = match (bc, max_edge) {
            (true, 8192) => (EDGE, packed[0] + below, 0),
            (true, _) => (EDGE / 2, below, 0),
            // Four bytes a texel instead of one, and the packed form of one texture beside it.
            (false, _) => (EDGE / 2, 4 * below, below),
        };
        println!("bc {bc}, up to {max_edge}: {held} bytes, peak {peak}");
        assert_eq!(texture.mips[0].width, first);
        assert_eq!(texture.format.is_block_compressed(), bc);
        assert!(held.abs_diff(expected) < 256, "{held} of {expected}");
        // Twice, since the window of a large level adds to the decoder's own memory.
        assert!(
            peak < expected + extra + 2 * FIXED,
            "{peak} bytes for a model of {expected}"
        );
    }
}
