//! A small software rasteriser: edge functions for coverage and a reciprocal-depth buffer, so the
//! depth test holds under perspective. Flat shaded per facet, which is what STL suits: it shares no
//! vertices, so there is nothing smoother to interpolate.

use super::math3d::{Projected, Vec3};

/// Triangles with a vertex this close to the eye are dropped rather than divided by. Clipping
/// would keep them, but an orbit round a centred model only meets this zoomed inside it.
pub const NEAR_PLANE: f32 = 0.05;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shade {
    /// Colour at full light, 0..1 a channel.
    pub base: [f32; 3],
    pub ambient: f32,
    pub diffuse: f32,
    /// Key light in view space, from the surface toward the light. The eye looks down +z, so a
    /// headlight points back along -z and a facet facing the viewer is lit.
    pub key: Vec3,
    /// Fill from below and behind, so the far side is dim rather than black.
    pub fill: f32,
}

impl Default for Shade {
    fn default() -> Shade {
        Shade {
            base: [0.78, 0.80, 0.86],
            ambient: 0.16,
            diffuse: 0.90,
            key: Vec3::new(-0.40, 0.50, -0.77),
            fill: 0.16,
        }
    }
}

const FILL_DIR: Vec3 = Vec3::new(0.35, -0.35, 0.87);

impl Shade {
    /// One facet's colour; `normal` in view space.
    pub fn colour(&self, normal: Vec3) -> [u8; 3] {
        let n = normal.normalize();
        let k = self.ambient
            + self.diffuse * n.dot(self.key.normalize()).max(0.0)
            + self.fill * n.dot(FILL_DIR.normalize()).max(0.0);
        self.base.map(|c| byte(c * k))
    }
}

fn byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0) as u8
}

/// The depth buffer for a colour buffer the caller owns (the canvas's pixels).
#[derive(Debug, Clone, Default)]
pub struct Target {
    width: u32,
    height: u32,
    depth: Vec<f32>,
}

impl Target {
    /// Sized to `width x height`, reallocating only when that changed.
    pub fn aim(&mut self, width: u32, height: u32) {
        self.width = width.max(1);
        self.height = height.max(1);
        let want = self.width as usize * self.height as usize;
        if self.depth.len() != want {
            self.depth = vec![0.0; want];
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Fill `colour` with the background and clear the depth: zero is "nothing yet", since
    /// reciprocal depth is positive in front of the eye.
    pub fn clear(&mut self, colour: &mut [u8], rgb: [u8; 3]) {
        for px in colour.as_chunks_mut::<3>().0 {
            px.copy_from_slice(&rgb);
        }
        self.depth.fill(0.0);
    }

    /// One facet, flat shaded, depth tested. `colour` is `width x height` RGB.
    pub fn triangle(
        &mut self,
        colour: &mut [u8],
        [a, b, c]: [Projected; 3],
        shade: &Shade,
        normal: Vec3,
    ) {
        if a.view_z < NEAR_PLANE || b.view_z < NEAR_PLANE || c.view_z < NEAR_PLANE {
            return;
        }
        let (fw, fh) = (self.width as f32, self.height as f32);
        let lo_x = a.x.min(b.x).min(c.x).floor().max(0.0);
        let hi_x = a.x.max(b.x).max(c.x).ceil().min(fw - 1.0);
        let lo_y = a.y.min(b.y).min(c.y).floor().max(0.0);
        let hi_y = a.y.max(b.y).max(c.y).ceil().min(fh - 1.0);
        if hi_x < lo_x || hi_y < lo_y {
            return;
        }
        let area = edge(&a, &b, c.x, c.y);
        if area == 0.0 {
            return;
        }
        let inv_area = 1.0 / area;
        let rgb = shade.colour(normal);
        let w = self.width as usize;
        for y in lo_y as usize..=hi_y as usize {
            let py = y as f32 + 0.5;
            for x in lo_x as usize..=hi_x as usize {
                let px = x as f32 + 0.5;
                let w0 = edge(&b, &c, px, py);
                let w1 = edge(&c, &a, px, py);
                let w2 = edge(&a, &b, px, py);
                let inside = if area > 0.0 {
                    w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0
                } else {
                    w0 <= 0.0 && w1 <= 0.0 && w2 <= 0.0
                };
                if !inside {
                    continue;
                }
                let inv_w = (w0 * a.inv_w + w1 * b.inv_w + w2 * c.inv_w) * inv_area;
                let idx = y * w + x;
                if inv_w <= self.depth[idx] {
                    continue;
                }
                self.depth[idx] = inv_w;
                if let Some(px) = colour.get_mut(idx * 3..idx * 3 + 3) {
                    px.copy_from_slice(&rgb);
                }
            }
        }
    }
}

/// Twice the signed area of (a, b, p): which side of the edge p is on.
fn edge(a: &Projected, b: &Projected, px: f32, py: f32) -> f32 {
    (b.x - a.x) * (py - a.y) - (b.y - a.y) * (px - a.x)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f32, y: f32, w: f32) -> Projected {
        Projected {
            x,
            y,
            inv_w: 1.0 / w,
            view_z: w,
        }
    }

    fn target(w: u32, h: u32) -> (Target, Vec<u8>) {
        let mut t = Target::default();
        t.aim(w, h);
        let mut c = vec![0; (w * h * 3) as usize];
        t.clear(&mut c, [0, 0, 0]);
        (t, c)
    }

    const WHITE: Shade = Shade {
        base: [1.0, 1.0, 1.0],
        ambient: 0.16,
        diffuse: 0.90,
        key: Vec3::new(-0.40, 0.50, -0.77),
        fill: 0.16,
    };

    #[test]
    fn a_triangle_covers_exactly_the_pixels_inside_it() {
        let (mut t, mut c) = target(8, 8);
        let n = Vec3::new(0.0, 0.0, 1.0);
        t.triangle(
            &mut c,
            [p(0., 0., 1.), p(4., 0., 1.), p(0., 4., 1.)],
            &WHITE,
            n,
        );
        let at = |x: usize, y: usize| c[(y * 8 + x) * 3];
        assert!(at(1, 1) > 0, "inside");
        assert_eq!(at(3, 3), 0, "past the hypotenuse");
        assert_eq!(at(6, 6), 0, "outside entirely");
        assert_eq!(at(1, 3), 0, "below the hypotenuse");
    }

    #[test]
    fn the_nearer_triangle_wins_whatever_the_draw_order() {
        let (mut t, mut c) = target(4, 4);
        let far = Shade {
            base: [1.0, 0.0, 0.0],
            ..WHITE
        };
        let near = Shade {
            base: [0.0, 1.0, 0.0],
            ..WHITE
        };
        let n = Vec3::new(0.0, 0.0, 1.0);
        let tri = |w| [p(0., 0., w), p(4., 0., w), p(0., 4., w)];
        t.triangle(&mut c, tri(1.0), &near, n);
        t.triangle(&mut c, tri(5.0), &far, n);
        let off = (4 + 1) * 3;
        assert_eq!(c[off], 0);
        assert!(c[off + 1] > 0);
    }

    #[test]
    fn a_vertex_behind_the_eye_or_off_screen_draws_nothing() {
        let (mut t, mut c) = target(4, 4);
        let n = Vec3::new(0.0, 0.0, 1.0);
        t.triangle(
            &mut c,
            [p(0., 0., -1.), p(4., 0., -1.), p(0., 4., -1.)],
            &WHITE,
            n,
        );
        let off = [p(-100., -100., 1.), p(-90., -100., 1.), p(-100., -90., 1.)];
        t.triangle(&mut c, off, &WHITE, n);
        let off = [p(100., 100., 1.), p(110., 100., 1.), p(100., 110., 1.)];
        t.triangle(&mut c, off, &WHITE, n);
        assert!(c.iter().all(|b| *b == 0));
    }

    #[test]
    fn shading_is_brightest_on_a_facet_facing_the_eye() {
        let s = Shade::default();
        assert!(s.colour(Vec3::new(0.0, 0.0, -1.0))[0] > s.colour(Vec3::new(0.0, 0.0, 1.0))[0]);
    }
}
