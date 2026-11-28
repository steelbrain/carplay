//! The backdrop behind every page (`docs/design/ui.md` 1.1): a dusk sky over a dark road
//! at night, a pale sky over a grey road by day. One mesh of vertex-coloured triangles, no
//! image: drawn procedurally for this project, about 230 vertices at night (60 by day), and
//! the same on every frame for a given screen size and appearance.

use egui::{Color32, Mesh, Pos2, Rect, Shape, pos2};

use crate::theme::Palette;

/// Where the horizon is, as a fraction of the screen height from the top.
const HORIZON: f32 = 0.74;
/// Where the sky's colours sit between the top (0) and the horizon (1).
const SKY_STOPS: [f32; 4] = [0.0, 0.42, 0.78, 1.0];
/// Height of the glow above the horizon, in points.
const GLOW: f32 = 48.0;
/// Ground distance of the bottom edge (1) and of the farthest road marking drawn.
const FAR: f32 = 40.0;
/// Stars drawn at night.
const STARS: u32 = 42;

/// The backdrop for `screen` as a shape.
pub(crate) fn shape(screen: Rect, p: &Palette) -> Shape {
    Shape::mesh(mesh(screen, p))
}

fn mesh(screen: Rect, p: &Palette) -> Mesh {
    let mut m = Mesh::default();
    let (left, right) = (screen.left(), screen.right());
    let horizon = screen.top() + screen.height() * HORIZON;
    let sky_y = |t: f32| screen.top() + (horizon - screen.top()) * t;

    for i in 0..3 {
        band(
            &mut m,
            left,
            right,
            (sky_y(SKY_STOPS[i]), p.sky[i]),
            (sky_y(SKY_STOPS[i + 1]), p.sky[i + 1]),
        );
    }
    // The last light of the day, just above the horizon.
    band(
        &mut m,
        left,
        right,
        (horizon - GLOW, Color32::TRANSPARENT),
        (horizon, p.horizon.gamma_multiply(0.35)),
    );
    band(
        &mut m,
        left,
        right,
        (horizon, p.ground[0]),
        (screen.bottom(), p.ground[1]),
    );
    band(
        &mut m,
        left,
        right,
        (horizon - 0.5, p.horizon),
        (horizon + 1.0, p.horizon.gamma_multiply(0.4)),
    );
    if p.star.a() > 0 {
        stars(&mut m, screen, horizon, p.star);
    }
    road(&mut m, screen, horizon, p);
    m
}

/// A full-width band from `top` to `bottom`, each with its colour.
fn band(m: &mut Mesh, left: f32, right: f32, top: (f32, Color32), bottom: (f32, Color32)) {
    quad(
        m,
        [
            (pos2(left, top.0), top.1),
            (pos2(right, top.0), top.1),
            (pos2(right, bottom.0), bottom.1),
            (pos2(left, bottom.0), bottom.1),
        ],
    );
}

/// Two triangles through four corners, clockwise.
fn quad(m: &mut Mesh, corners: [(Pos2, Color32); 4]) {
    #[allow(clippy::cast_possible_truncation)] // Meshes here stay far below 2^32 vertices.
    let base = m.vertices.len() as u32;
    for (pos, color) in corners {
        m.colored_vertex(pos, color);
    }
    m.add_triangle(base, base + 1, base + 2);
    m.add_triangle(base, base + 2, base + 3);
}

/// A road running from the bottom edge to a vanishing point on the horizon, with its two
/// edges and dashes along the middle, in perspective: a point at ground distance `z` (1 at
/// the bottom edge) is `(bottom - horizon) / z` below the horizon.
fn road(m: &mut Mesh, screen: Rect, horizon: f32, p: &Palette) {
    let cx = screen.center().x;
    let depth = screen.bottom() - horizon;
    let half = (screen.width() * 0.3).min(screen.height() * 0.75);
    let at = |x: f32, z: f32| pos2(cx + x / z, horizon + depth / z);
    let fade = |z: f32| {
        let t = ((z - 1.0) / (FAR - 1.0)).clamp(0.0, 1.0);
        1.0 - t
    };
    // The surface: fades out towards the horizon.
    let far_color = p.road.gamma_multiply(0.0);
    quad(
        m,
        [
            (at(-half, FAR), far_color),
            (at(half, FAR), far_color),
            (at(half, 1.0), p.road),
            (at(-half, 1.0), p.road),
        ],
    );
    // The edges: 3 points wide at the bottom, thinning with distance.
    for side in [-1.0, 1.0] {
        let x = side * half;
        quad(
            m,
            [
                (at(x - 1.5, FAR), far_color),
                (at(x + 1.5, FAR), far_color),
                (at(x + 1.5, 1.0), p.road_line),
                (at(x - 1.5, 1.0), p.road_line),
            ],
        );
    }
    // Dashes along the middle, each as long as the gap after it.
    let mut z = 1.0;
    while z < FAR * 0.6 {
        let (near, far) = (z, z * 1.35);
        let w = 4.0;
        quad(
            m,
            [
                (at(-w, far), p.road_line.gamma_multiply(fade(far))),
                (at(w, far), p.road_line.gamma_multiply(fade(far))),
                (at(w, near), p.road_line.gamma_multiply(fade(near))),
                (at(-w, near), p.road_line.gamma_multiply(fade(near))),
            ],
        );
        z = far * 1.35;
    }
}

/// Small faint stars in the upper sky, at fixed pseudo-random places (the same on every
/// frame and every run).
fn stars(m: &mut Mesh, screen: Rect, horizon: f32, color: Color32) {
    let mut seed: u32 = 0x9e37_79b9;
    let mut next = || {
        // xorshift32
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        #[allow(clippy::cast_precision_loss)]
        let unit = (seed >> 8) as f32 / (1u32 << 24) as f32;
        unit
    };
    let sky_height = (horizon - screen.top()) * 0.62;
    for _ in 0..STARS {
        let across = screen.left() + next() * screen.width();
        // More stars higher up.
        let down = screen.top() + next().powi(2) * sky_height;
        let radius = 0.6 + next() * 0.9;
        let shade = color.gamma_multiply(0.35 + next() * 0.65);
        quad(
            m,
            [
                (pos2(across, down - radius), shade),
                (pos2(across + radius, down), shade),
                (pos2(across, down + radius), shade),
                (pos2(across - radius, down), shade),
            ],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backdrop_is_small_and_covers_the_screen() {
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(853.0, 480.0));
        for p in [Palette::DARK, Palette::LIGHT] {
            let m = mesh(screen, &p);
            assert!(m.is_valid());
            assert!(m.vertices.len() < 400, "{} vertices", m.vertices.len());
            let bounds = m.calc_bounds();
            assert!(bounds.expand(0.5).contains_rect(screen) || bounds.contains_rect(screen));
        }
        // The same picture every time.
        assert_eq!(
            mesh(screen, &Palette::DARK).vertices,
            mesh(screen, &Palette::DARK).vertices
        );
    }
}
