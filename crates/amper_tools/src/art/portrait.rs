//! Portraits from the packed model, using the same single-clip rigs as gameview.
#![allow(clippy::disallowed_methods)]

use super::{
    Result, Unit,
    config::{Frame, Portrait},
    gameview,
    sheet::{self, Image, Rect},
};
use amper_anim::{Pose, Skeleton};
use amper_client::{
    assets::Model,
    glam::{Mat4, Vec3, camera::rh},
};

/// Render the configured icons from the packed unit and compose their labelled sheet.
///
/// # Errors
///
/// Reports invalid framing or animation inputs, rendering errors and output failures.
pub fn run(unit: &Unit, backend: &str, summary: &mut super::Summary) -> Result<()> {
    let (model, gpu, look) = gameview::load(unit, backend)?;
    let entries = &unit.config.portraits;
    let column = |p: &Portrait| p.size[0].max(sheet::text_width(&p.name)) + 12;
    let width = entries
        .iter()
        .try_fold(0u32, |w, p| w.checked_add(column(p)))
        .ok_or("portrait sheet too wide")?;
    let height = entries.iter().map(|p| p.size[1]).max().unwrap_or(0) + 36;
    let mut sheet = Image::new(width, height, [128; 3])?;
    let dir = unit.out.join("portrait");
    let mut manifest = Vec::new();
    let mut x = 0;
    for p in entries {
        let clip = p.clip.as_ref().or_else(|| {
            unit.config
                .clips
                .iter()
                .map(|c| &c.name)
                .find(|n| model.clip(n).is_some())
        });
        let (view, projection) = camera(&model, p, clip.map(String::as_str))
            .map_err(|e| format!("portrait {:?}: {e}", p.name))?;
        let [w, h] = p.size;
        let factor = if w.min(h) < 256 { 4 } else { 2 };
        let clips = clip.map_or(&[][..], std::slice::from_ref);
        let tile = (clip.map(|_| 0), p.seconds, view, projection);
        let frame = gameview::render(
            model.clone(),
            gpu,
            [w * factor, h * factor],
            clips,
            vec![tile],
            None,
            look,
        )
        .map_err(|e| format!("portrait {:?}: {e}", p.name))?
        .pop()
        .ok_or("no portrait frame")?;
        let image = Image::downsample(&frame, p.size, p.background)?;
        let file = format!("{}.png", p.name);
        image.write_rgba(&dir.join(&file))?;
        summary.artifact(&format!("portrait:{}", p.name), &dir.join(&file));
        manifest.push(serde_json::json!({"name":p.name,"size":p.size,"file":file}));
        let span = column(p);
        sheet.draw(
            &image,
            Rect {
                x: x + (span - w) / 2,
                y: (height - 24 - h) / 2,
                w,
                h,
            },
        );
        sheet.text(x + 6, height - 20, span - 12, &p.name, [255; 3]);
        x += span;
    }
    sheet.write_png(&dir.join("sheet.png"))?;
    summary.artifact("portrait_sheet", &dir.join("sheet.png"));
    let path = dir.join("portraits.json");
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("{}: {e}", path.display()))?;
    summary.artifact("portraits", &path);
    summary.say(format_args!("{}", path.display()));
    Ok(())
}

fn camera(model: &Model, p: &Portrait, clip: Option<&str>) -> Result<(Mat4, Mat4)> {
    let mut palette = Vec::new();
    let mut target = None;
    if let Some(skin) = &model.skin {
        let skeleton = Skeleton::from_skin(skin).map_err(|e| e.to_string())?;
        let mut pose = Pose::rest(&skeleton);
        if let Some(name) = clip {
            let clip = model
                .clip(name)
                .ok_or_else(|| format!("unknown clip {name:?}"))?;
            skeleton.sample(clip, p.seconds, true, &mut pose);
        }
        let mut globals = vec![Mat4::IDENTITY; skeleton.bone_count()];
        skeleton.globals(&pose, Mat4::IDENTITY, &mut globals);
        if clip.is_some() {
            palette.extend(
                skin.joints
                    .iter()
                    .map(|j| globals[j.bone as usize] * j.inverse_bind),
            );
        }
        if let Some((bone, _)) = &p.target {
            target = skeleton
                .find(bone)
                .map(|i| globals[i].transform_point3(Vec3::ZERO));
        }
    }
    let mut points = Vec::new();
    let mut indices = Vec::new();
    for prim in model
        .meshes
        .iter()
        .filter(|m| m.lod == 0)
        .flat_map(|m| &m.primitives)
    {
        let base = points.len();
        indices.extend(prim.indices.iter().map(|i| base + i as usize));
        points.extend(prim.vertices.iter().map(|v| {
            let point = Vec3::from_array(v.position);
            if palette.is_empty() {
                return point;
            }
            v.joints
                .iter()
                .zip(v.weights)
                .filter(|(_, w)| *w > 0)
                .map(|(&joint, w)| {
                    palette[joint as usize].transform_point3(point) * (f32::from(w) / 255.)
                })
                .sum()
        }));
    }
    let (low, high) = bounds(points.iter().copied())?;
    let (sy, cy) = p.yaw.to_radians().sin_cos();
    let (sp, cp) = p.pitch.to_radians().sin_cos();
    let toward = Vec3::new(sy * cp, sp, cy * cp);
    let up = Vec3::new(-sy * sp, cp, -cy * sp);
    let rotation = rh::view::look_at_mat4(Vec3::ZERO, -toward, up);
    let [w, h] = p.size.map(|v| v as f32);
    let (centre, scale) = if let Some((bone, radius)) = &p.target {
        (
            target.ok_or_else(|| format!("unknown bone {bone:?}"))?,
            radius / w.min(h),
        )
    } else {
        let fraction = match p.frame {
            Frame::Full => 1.,
            Frame::Bust => 0.45,
            Frame::Head => 0.22,
        };
        let bottom = if matches!(p.frame, Frame::Full) {
            low.y
        } else {
            high.y - (high.y - low.y) * fraction
        };
        // Fit the visible portion of each triangle. A long edge can cross the
        // cut plane even if neither endpoint sits near it.
        let mut crop = Vec::new();
        for tri in indices.as_chunks::<3>().0 {
            let [a, b, c] = tri.map(|i| points[i]);
            for (start, end) in [(a, b), (b, c), (c, a)] {
                if start.y >= bottom {
                    crop.push(start);
                }
                if (start.y < bottom) != (end.y < bottom) {
                    crop.push(start.lerp(end, (bottom - start.y) / (end.y - start.y)));
                }
            }
        }
        let (a, b) = bounds(crop.into_iter().map(|v| rotation.transform_point3(v)))?;
        let half = (b - a) * 0.5;
        (
            rotation.inverse().transform_point3((a + b) * 0.5),
            (half.x / w).max(half.y / h),
        )
    };
    let scale = scale / (1. - 2. * p.margin);
    let (x, y) = (scale * w, scale * h);
    let distance = ((high - low).length() + ((high + low) * 0.5 - centre).length()).max(0.1) * 2.;
    let view = rh::view::look_at_mat4(centre + toward * distance, centre, up);
    Ok((
        view,
        rh::proj::directx::orthographic(-x, x, -y, y, 0.001, distance * 2.),
    ))
}

fn bounds(points: impl Iterator<Item = Vec3>) -> Result<(Vec3, Vec3)> {
    let mut low = Vec3::splat(f32::INFINITY);
    let mut high = -low;
    for point in points {
        low = low.min(point);
        high = high.max(point);
    }
    if low.x > high.x {
        return Err("no vertices in pack".into());
    }
    Ok((low, high))
}
