//! UIKit geometry for the winit Metal drawable. Touch locations are relative
//! to the full view. Winit 0.30's inner rectangle excludes the unsafe edges.

/// Logical insets in top, right, bottom, left order. Query each frame since
/// UIKit can change an inset without resizing the window.
#[cfg(target_os = "ios")]
pub fn safe_area(window: &winit::window::Window) -> [f32; 4] {
    let (Ok(inner), Ok(outer)) = (window.inner_position(), window.outer_position()) else {
        return [0.; 4];
    };
    insets(
        window.outer_size().into(),
        window.inner_size().into(),
        [
            inner.x.saturating_sub(outer.x),
            inner.y.saturating_sub(outer.y),
        ],
        window.scale_factor() as f32,
    )
}

fn insets(full: [u32; 2], safe: [u32; 2], offset: [i32; 2], scale: f32) -> [f32; 4] {
    let axis = |i: usize| {
        let gap = full[i].saturating_sub(safe[i]);
        let start = (offset[i].max(0) as u32).min(gap);
        (start as f32 / scale, (gap - start) as f32 / scale)
    };
    let (left, right) = axis(0);
    let (top, bottom) = axis(1);
    [top, right, bottom, left]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portrait_and_rotated_insets_are_in_points() {
        assert_eq!(
            insets([1170, 2532], [1170, 2289], [0, 141], 3.),
            [47., 0., 34., 0.]
        );
        assert_eq!(
            insets([1688, 780], [1500, 738], [94, 0], 2.),
            [0., 47., 21., 47.]
        );
    }

    #[test]
    fn stale_bounds_during_rotation_cannot_underflow() {
        assert_eq!(
            insets([100, 200], [101, 180], [-1, 30], 2.),
            [10., 0., 0., 0.]
        );
    }
}
