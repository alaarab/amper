//! Asset import, validation and packing for the command line.

use std::{
    ffi::OsString,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use amper_assets::{
    Model, Texture, TexturePacking, TextureUsage, read_model, read_zpak, write_zpak,
};
use amper_client_core::{DataPath, Error};
use sha2::{Digest, Sha256};

const HELP: &str = "Usage: amper pack [--check] [--allow-missing] [--report] [--out-dir DIR] [--sidecar JSON]\n\
    [--clips CLIPS.zpak]... [--max-texture-size PX] [--usage color|normal|data|scalar] [--budget-bytes N] [--dense]\n\
    INPUT.glb|INPUT.png|INPUT.ktx2|INPUT.zpak ...\n\
    --check validates source and baked data without writing files.\n\
    --allow-missing permits local check runs without the validator or every input.\n\
    --report prints source bytes, packed bytes, import and pack times, and asset counts.\n\
    The built-in encoder writes BC7 for color and data, BC4 for scalar, and BC5 for normals.\n\
    --color-encoding bc7|legacy|rgba8 selects shipping, BC1/BC3, or golden capture output.\n\
    --sidecar selects .anim.json or .export-report.json for one GLB.\n\
    --clips adds the clips of a clips file from amper retarget to one GLB; repeatable.\n\
    --dense compresses again for a smaller download. Packing takes longer; the content is the same.\n\
    --budget-bytes fails when the combined output exceeds the supplied byte limit.";

/// Process asset inputs and check the combined budget before publishing staged outputs.
///
/// # Errors
///
/// Reports invalid options, import or validation failures, budget overruns and output errors.
pub fn run(args: impl Iterator<Item = OsString>) -> Result<(), Error> {
    let Some(options) = Options::parse(args)? else {
        println!("{HELP}");
        return Ok(());
    };
    let mut total = 0u64;
    // Stage the output in memory until the whole requested budget can be verified.
    let mut outputs = Vec::new();
    for input in &options.inputs {
        let start = import_clock();
        let ext = input
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default();
        let source = match fs::metadata(input) {
            Ok(metadata) => metadata.len(),
            Err(error) if options.allow_missing && error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("{}: missing input, skipped", input.display());
                continue;
            }
            Err(error) => return Err(format!("{}: {error}", input.display()).into()),
        };
        if options.check && ext == "glb" {
            validate_glb(input, options.allow_missing, false)?;
        }
        let mut model = match ext {
            "glb" => {
                let mut model = read_model(
                    &DataPath::new(input),
                    options.sidecar.as_ref().map(DataPath::new).as_ref(),
                )?;
                for clips in &options.clips {
                    let label = clips.display().to_string();
                    let file = fs::read(clips).map_err(|error| format!("{label}: {error}"))?;
                    let clips = read_zpak(&file).map_err(|error| format!("{label}: {error}"))?;
                    crate::retarget::merge_clips(&mut model, clips, &label)?;
                }
                model
            }
            "png" | "ktx2" => Model {
                textures: vec![Texture::from_bytes(
                    stem(input)?,
                    options.usage,
                    &fs::read(input)?,
                )?],
                ..Model::default()
            },
            "zpak" if options.check => read_zpak(&fs::read(input)?)?,
            _ => return Err(format!("unsupported pack input {}", input.display()).into()),
        };
        let import_time = start.elapsed();
        let texture_count = model.textures.len();
        for warning in &model.warnings {
            eprintln!("{}: warning: {warning}", input.display());
        }

        let (bytes, pack_time) = if ext == "zpak" {
            (None, Duration::ZERO)
        } else {
            let pack_start = import_clock();
            let bytes = write_zpak(&model, options.max_texture_size, &options.texture_packing)?;
            let bytes = if options.dense {
                crate::export::desktop::packs::dense(&bytes)?
            } else {
                bytes
            };
            let elapsed = pack_start.elapsed();
            if options.check {
                let mut decoded = read_zpak(&bytes)?;
                check_round_trip(input, &mut model, &mut decoded, options.max_texture_size)?;
            }
            (Some(bytes), elapsed)
        };
        let packed = bytes.as_ref().map_or(source, |bytes| bytes.len() as u64);
        total = total
            .checked_add(packed)
            .ok_or("combined pack size overflows")?;
        if options.report {
            println!(
                "{}\tsource={} B\tpacked={} B\timport={:.2} ms\tpack={:.2} ms\tmeshes={}\tclips={}\ttextures={}",
                input.display(),
                source,
                packed,
                import_time.as_secs_f64() * 1000.0,
                pack_time.as_secs_f64() * 1000.0,
                model.meshes.len(),
                model.clips.len(),
                texture_count
            );
        }
        if let Some(bytes) = bytes.filter(|_| !options.check) {
            let hash = Sha256::digest(&bytes);
            let hex: String = hash[..8].iter().map(|byte| format!("{byte:02x}")).collect();
            let path = options.out_dir.join(format!("{}-{hex}.zpak", stem(input)?));
            outputs.push((path, bytes));
        }
    }
    if options.report {
        println!("Total\tpacked={total} B");
    }
    if let Some(budget) = options.budget.filter(|&budget| total > budget) {
        return Err(format!("packs exceed budget ({total} bytes > {budget} bytes)").into());
    }
    if !outputs.is_empty() {
        fs::create_dir_all(&options.out_dir)?;
    }
    for (path, bytes) in outputs {
        write_pack(&path, &bytes)?;
        println!("{}", path.display());
    }
    Ok(())
}

/// Fails when packing changed the model: texture names, usages or sizes past the cap, or any
/// other model data. Clears both models' textures to compare the rest.
pub(crate) fn check_round_trip(
    input: &Path,
    model: &mut Model,
    decoded: &mut Model,
    max_texture_size: u32,
) -> Result<(), Error> {
    if decoded.textures.len() != model.textures.len()
        || decoded
            .textures
            .iter()
            .zip(&model.textures)
            .any(|(baked, input)| {
                baked.name != input.name
                    || baked.usage != input.usage
                    || baked.mips[0].width.max(baked.mips[0].height) > max_texture_size
            })
    {
        return Err(format!(
            "{}: texture metadata changed on pack round trip",
            input.display()
        )
        .into());
    }
    decoded.textures.clear();
    model.textures.clear();
    if decoded != model {
        return Err(format!("{}: model data changed on pack round trip", input.display()).into());
    }
    Ok(())
}

/// The `--color-encoding` names.
pub(crate) fn texture_packing(name: &str) -> Result<TexturePacking, Error> {
    match name {
        "bc7" => Ok(TexturePacking::Bc7),
        "legacy" => Ok(TexturePacking::LegacyBc),
        "rgba8" => Ok(TexturePacking::UncompressedColor),
        _ => Err("unknown color encoding (expected bc7, legacy, or rgba8)".into()),
    }
}

#[allow(clippy::disallowed_methods)]
fn import_clock() -> std::time::Instant {
    std::time::Instant::now()
}

pub(crate) fn validate_glb(path: &Path, allow_missing: bool, quiet: bool) -> Result<(), Error> {
    // `gltf_validator <file.glb>` (the Khronos validator behind a small wrapper on the dev machines) prints a
    // summary and its messages to stdout and exits 1 on any error. It writes no report files.
    let output = Command::new("gltf_validator")
        .arg(path)
        .stdin(Stdio::null())
        .output();
    match output {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            if !quiet && let Some(summary) = text.lines().find(|line| line.contains(" errors, ")) {
                eprintln!("{}", summary.trim());
            }
            Ok(())
        }
        Ok(output) => {
            let text = String::from_utf8_lossy(&output.stdout);
            Err(format!(
                "{}: glTF Validator found errors ({}):\n{}",
                path.display(),
                output.status,
                text.trim_end()
            )
            .into())
        }
        Err(error) if allow_missing && error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!(
                "{}: gltf_validator unavailable; using importer and pack checks",
                path.display()
            );
            Ok(())
        }
        Err(error) => {
            Err(format!("{}: could not run gltf_validator: {error}", path.display()).into())
        }
    }
}

fn stem(path: &Path) -> Result<String, Error> {
    path.file_stem()
        .and_then(|s| s.to_str())
        .map(str::to_owned)
        .ok_or_else(|| format!("{}: expected a UTF-8 file name", path.display()).into())
}

fn write_pack(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    match fs::read(path) {
        Ok(existing) if existing == bytes => return Ok(()),
        Ok(_) => return Err(format!("content hash collision for {}", path.display()).into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }

    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temp)?;
    let result = (|| {
        file.write_all(bytes)?;
        drop(file);
        // A competing process may publish the same pack first. Link publishes a complete file
        // only if the destination is absent.
        match fs::hard_link(&temp, path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && fs::read(path)? == bytes => {
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    })();
    let cleanup = fs::remove_file(&temp);
    result.and_then(|()| Ok(cleanup?))
}

struct Options {
    inputs: Vec<PathBuf>,
    sidecar: Option<PathBuf>,
    clips: Vec<PathBuf>,
    out_dir: PathBuf,
    max_texture_size: u32,
    usage: TextureUsage,
    texture_packing: TexturePacking,
    budget: Option<u64>,
    dense: bool,
    check: bool,
    allow_missing: bool,
    report: bool,
}

impl Options {
    fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Option<Self>, Error> {
        let mut options = Self {
            inputs: Vec::new(),
            sidecar: None,
            clips: Vec::new(),
            out_dir: PathBuf::from("."),
            max_texture_size: 1024,
            usage: TextureUsage::Color,
            texture_packing: TexturePacking::default(),
            budget: None,
            dense: false,
            check: false,
            allow_missing: false,
            report: false,
        };
        while let Some(arg) = args.next() {
            let mut value = || {
                args.next().ok_or_else(|| -> Error {
                    format!("missing value for {}", arg.to_string_lossy()).into()
                })
            };
            match arg.to_str() {
                Some("--help" | "-h") => return Ok(None),
                Some("--dense") => options.dense = true,
                Some("--check") => options.check = true,
                Some("--allow-missing") => options.allow_missing = !amper_tools::in_ci(),
                Some("--report") => options.report = true,
                Some("--out-dir") => options.out_dir = value()?.into(),
                Some("--sidecar") => options.sidecar = Some(value()?.into()),
                Some("--clips") => options.clips.push(value()?.into()),
                Some("--max-texture-size") => options.max_texture_size = parse_number(value()?)?,
                Some("--budget-bytes") => options.budget = Some(parse_number(value()?)?),
                Some("--color-encoding") => {
                    options.texture_packing =
                        texture_packing(value()?.to_str().unwrap_or_default())?;
                }
                Some("--usage") => {
                    options.usage =
                        match value()?.to_str() {
                            Some("color") => TextureUsage::Color,
                            Some("normal") => TextureUsage::Normal,
                            Some("data") => TextureUsage::Data,
                            Some("scalar") => TextureUsage::Scalar,
                            _ => return Err(
                                "unknown texture usage (expected color, normal, data, or scalar)"
                                    .into(),
                            ),
                        }
                }
                Some("--") => {
                    options.inputs.extend(args.map(PathBuf::from));
                    break;
                }
                Some(flag) if flag.starts_with('-') => {
                    return Err(format!("unknown option {flag}").into());
                }
                _ => options.inputs.push(arg.into()),
            }
        }
        if options.inputs.is_empty() {
            return Err("pack requires at least one input (see --help)".into());
        }
        if options.max_texture_size == 0 {
            return Err("texture cap must be positive".into());
        }
        if options.sidecar.is_some()
            && (options.inputs.len() != 1
                || options.inputs[0].extension().is_none_or(|ext| ext != "glb"))
        {
            return Err("--sidecar requires exactly one GLB input".into());
        }
        if !options.clips.is_empty()
            && (options.inputs.len() != 1
                || options.inputs[0].extension().is_none_or(|ext| ext != "glb"))
        {
            return Err("--clips requires exactly one GLB input".into());
        }
        Ok(Some(options))
    }
}

fn parse_number<T: std::str::FromStr>(value: OsString) -> Result<T, Error> {
    value
        .to_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("invalid integer {}", value.to_string_lossy()).into())
}
