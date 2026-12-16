//! Emit six canvas draw lists for a preview tool or editor integration.
use amper_2d::{Transform2D, Vec2};
use amper_physics::dim2::Shape2D;

fn main() {
    let transform = Transform2D {
        position: Vec2::new(80., 100.),
        rotation: 0.3,
        ..Default::default()
    };
    for (i, shape) in [
        Shape2D::Circle(1.),
        Shape2D::Rectangle(Vec2::new(1., 0.7)),
        Shape2D::Capsule {
            radius: 0.55,
            half_segment: 0.7,
        },
        Shape2D::ConvexPolygon(vec![Vec2::NEG_Y, Vec2::X, Vec2::Y, Vec2::NEG_X]),
        Shape2D::Segment([Vec2::NEG_X, Vec2::X]),
        Shape2D::ConcavePolygon(vec![[Vec2::NEG_X, Vec2::Y], [Vec2::Y, Vec2::X]]),
    ]
    .into_iter()
    .enumerate()
    {
        let g = shape.gizmo(transform, 40.).unwrap();
        println!("{}", serde_json::to_string(&(i, g)).unwrap());
    }
}
