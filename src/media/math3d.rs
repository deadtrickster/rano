//! Just enough 3D for a mesh viewer: vectors, an orbit, and the camera transform.

use std::ops::{Add, Mul, Neg, Sub};

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const fn new(x: f32, y: f32, z: f32) -> Vec3 {
        Vec3 { x, y, z }
    }

    pub const fn splat(v: f32) -> Vec3 {
        Vec3 { x: v, y: v, z: v }
    }

    pub fn dot(self, o: Vec3) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    pub fn cross(self, o: Vec3) -> Vec3 {
        Vec3::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }

    pub fn length_sq(self) -> f32 {
        self.dot(self)
    }

    pub fn length(self) -> f32 {
        self.length_sq().sqrt()
    }

    /// Unit length, or zero for a vector too short to have a direction.
    pub fn normalize(self) -> Vec3 {
        let len = self.length();
        if len <= 1e-20 {
            Vec3::default()
        } else {
            self * (1.0 / len)
        }
    }

    pub fn min(self, o: Vec3) -> Vec3 {
        Vec3::new(self.x.min(o.x), self.y.min(o.y), self.z.min(o.z))
    }

    pub fn max(self, o: Vec3) -> Vec3 {
        Vec3::new(self.x.max(o.x), self.y.max(o.y), self.z.max(o.z))
    }
}

impl Add for Vec3 {
    type Output = Vec3;
    fn add(self, o: Vec3) -> Vec3 {
        Vec3::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}

impl Sub for Vec3 {
    type Output = Vec3;
    fn sub(self, o: Vec3) -> Vec3 {
        Vec3::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}

impl Mul<f32> for Vec3 {
    type Output = Vec3;
    fn mul(self, s: f32) -> Vec3 {
        Vec3::new(self.x * s, self.y * s, self.z * s)
    }
}

impl Neg for Vec3 {
    type Output = Vec3;
    fn neg(self) -> Vec3 {
        self * -1.0
    }
}

/// Row-major: `m[row][col]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mat3 {
    pub m: [[f32; 3]; 3],
}

impl Mat3 {
    pub fn mul_vec(&self, v: Vec3) -> Vec3 {
        let m = &self.m;
        Vec3::new(
            m[0][0] * v.x + m[0][1] * v.y + m[0][2] * v.z,
            m[1][0] * v.x + m[1][1] * v.y + m[1][2] * v.z,
            m[2][0] * v.x + m[2][1] * v.y + m[2][2] * v.z,
        )
    }
}

/// A rotation as the angle pair a drag produces. Yaw and pitch rather than a quaternion: an
/// orbit has no roll to keep, and this cannot drift.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Orbit {
    pub yaw: f32,
    pub pitch: f32,
}

impl Orbit {
    /// A shade under a right angle.
    pub const MAX_PITCH: f32 = 1.5533;

    /// Pitch first, then yaw: a vertical drag tips the model toward the viewer whatever the yaw.
    pub fn matrix(&self) -> Mat3 {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        Mat3 {
            m: [
                [cy, sy * sp, -sy * cp],
                [0.0, cp, sp],
                [sy, -cy * sp, cy * cp],
            ],
        }
    }

    pub fn clamp_pitch(p: f32) -> f32 {
        p.clamp(-Orbit::MAX_PITCH, Orbit::MAX_PITCH)
    }
}

/// A vertex after the camera: where it lands, and how far away.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Projected {
    pub x: f32,
    pub y: f32,
    /// Reciprocal depth: linear in screen space, so interpolating it keeps the depth test right
    /// under perspective.
    pub inv_w: f32,
    /// View-space z, for the near-plane test.
    pub view_z: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    /// How far the eye stands off the model, in model radii.
    pub distance: f32,
    /// Vertical field of view, radians.
    pub fov: f32,
    /// Screen centre, pixels.
    pub cx: f32,
    pub cy: f32,
    /// Eye to projection plane, pixels.
    pub focal: f32,
    /// A shift of the model across the view, in model radii, after rotation.
    pub pan: (f32, f32),
}

impl Camera {
    pub const DEFAULT_DISTANCE: f32 = 3.2;

    /// Fits the vertical extent; a wide viewport shows more to the sides.
    pub fn for_viewport(width: u32, height: u32, fov: f32) -> Camera {
        let (w, h) = (width.max(1) as f32, height.max(1) as f32);
        Camera {
            distance: Camera::DEFAULT_DISTANCE,
            fov,
            cx: w * 0.5,
            cy: h * 0.5,
            focal: (h * 0.5) / (fov * 0.5).tan(),
            pan: (0.0, 0.0),
        }
    }

    /// Model space to screen space, for a point already centred and scaled to about unit radius.
    pub fn project(&self, rotation: &Mat3, p: Vec3) -> Projected {
        let r = rotation.mul_vec(p);
        let (x, y) = (r.x + self.pan.0, r.y + self.pan.1);
        let view_z = r.z + self.distance;
        Projected {
            x: self.cx + x * self.focal / view_z,
            // Screen y grows downward.
            y: self.cy - y * self.focal / view_z,
            inv_w: 1.0 / view_z,
            view_z,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn vector_basics_and_a_right_handed_cross() {
        let (a, b) = (Vec3::new(1.0, 2.0, 3.0), Vec3::new(4.0, 5.0, 6.0));
        assert_eq!(a.dot(b), 32.0);
        assert_eq!(a.length_sq(), 14.0);
        assert!(close(a.normalize().length(), 1.0, 1e-5));
        assert_eq!(Vec3::splat(0.0).normalize().length(), 0.0);
        let c = Vec3::new(1.0, 0.0, 0.0).cross(Vec3::new(0.0, 1.0, 0.0));
        assert!(close(c.z, 1.0, 1e-6));
    }

    #[test]
    fn an_unrotated_camera_puts_the_origin_dead_centre() {
        let cam = Camera::for_viewport(100, 100, 0.9);
        let p = cam.project(&Orbit::default().matrix(), Vec3::default());
        assert!(close(p.x, cam.cx, 1e-3) && close(p.y, cam.cy, 1e-3));
        assert!(close(p.view_z, cam.distance, 1e-5));
    }

    #[test]
    fn yaw_swings_sideways_pitch_tips_and_pan_shifts() {
        let cam = Camera::for_viewport(200, 200, 0.9);
        let x = Vec3::new(1.0, 0.0, 0.0);
        let straight = cam.project(&Orbit::default().matrix(), x);
        let turned = cam.project(
            &Orbit {
                yaw: 0.5,
                pitch: 0.0,
            }
            .matrix(),
            x,
        );
        assert!(turned.x < straight.x);
        let y = Vec3::new(0.0, 1.0, 0.0);
        let tipped = cam.project(
            &Orbit {
                yaw: 0.0,
                pitch: 0.5,
            }
            .matrix(),
            y,
        );
        assert!(tipped.y < cam.project(&Orbit::default().matrix(), y).y);
        let panned = Camera {
            pan: (0.5, 0.0),
            ..cam
        }
        .project(&Orbit::default().matrix(), Vec3::default());
        assert!(panned.x > cam.cx && close(panned.y, cam.cy, 1e-3));
    }

    #[test]
    fn a_nearer_point_projects_further_out_with_larger_reciprocal_depth() {
        let cam = Camera::for_viewport(200, 200, 0.9);
        let rot = Orbit::default().matrix();
        let near = cam.project(&rot, Vec3::new(0.5, 0.0, -0.5));
        let far = cam.project(&rot, Vec3::new(0.5, 0.0, 0.5));
        assert!(near.view_z < far.view_z);
        assert!(near.x - cam.cx > far.x - cam.cx);
        assert!(near.inv_w > far.inv_w);
    }

    #[test]
    fn rotation_preserves_length() {
        let v = Vec3::new(0.3, -0.7, 0.4);
        let r = Orbit {
            yaw: 0.9,
            pitch: -0.4,
        }
        .matrix()
        .mul_vec(v);
        assert!(close(v.length(), r.length(), 1e-5));
    }
}
